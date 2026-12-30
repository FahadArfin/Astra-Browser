use crate::{Action, Settings};
use std::fmt::Write;
use std::sync::OnceLock;

const VK_NUMPAD0: u32 = 0x60;
const VK_ADD: u32 = 0x6B;
const VK_SUBTRACT: u32 = 0x6D;
const VK_OEM_PLUS: u32 = 0xBB;
const VK_OEM_MINUS: u32 = 0xBD;
const SHORTCUT_IN_USE: &str = "In use by another action";

#[derive(Clone, Copy)]
enum Key {
    Virtual(u32),
    Digit(u32),
    Plus,
    Minus,
}

#[derive(Clone, Copy)]
struct Chord {
    key: Key,
    ctrl: bool,
    shift: bool,
    alt: bool,
}

impl Chord {
    fn matches(self, vk: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
        self.ctrl == ctrl && self.alt == alt && self.key_events().any(|event| event == (vk, shift))
    }

    fn key_events(self) -> impl Iterator<Item = (u32, bool)> {
        let (vk, alternate_vk) = match self.key {
            Key::Virtual(vk) => (vk, None),
            Key::Digit(digit) => (u32::from(b'0') + digit, Some(VK_NUMPAD0 + digit)),
            Key::Plus => (VK_OEM_PLUS, Some(VK_ADD)),
            Key::Minus => (VK_OEM_MINUS, Some(VK_SUBTRACT)),
        };
        let shifted_plus = matches!(self.key, Key::Plus) && !self.shift;
        [
            Some((vk, self.shift)),
            alternate_vk.map(|vk| (vk, self.shift)),
            shifted_plus.then_some((VK_OEM_PLUS, true)),
        ]
        .into_iter()
        .flatten()
    }
}

struct Shortcut {
    id: &'static str,
    action: Action,
    label: &'static str,
    chords: &'static [&'static str],
}

macro_rules! shortcut {
    ($action:ident, $label:literal, $($chord:literal),+) => {
        shortcut!(stringify!($action), Action::$action, $label, $($chord),+)
    };
    ($id:expr, $action:expr, $label:literal, $($chord:literal),+) => {
        Shortcut { id: $id, action: $action, label: $label, chords: &[$($chord),+] }
    };
}

const SHORTCUTS: &[Shortcut] = &[
    shortcut!(NewTab, "New tab", "Ctrl+T"),
    shortcut!(CloseTab, "Close tab", "Ctrl+W", "Ctrl+F4"),
    shortcut!(
        Reopen,
        "Reopen the last closed tab, group or window",
        "Ctrl+Shift+T"
    ),
    shortcut!(NextTab, "Next tab", "Ctrl+Tab", "Ctrl+PageDown"),
    shortcut!(PrevTab, "Previous tab", "Ctrl+Shift+Tab", "Ctrl+PageUp"),
    shortcut!("SelectTab1", Action::SelectIndex(0), "First tab", "Ctrl+1"),
    shortcut!("SelectTab2", Action::SelectIndex(1), "Second tab", "Ctrl+2"),
    shortcut!("SelectTab3", Action::SelectIndex(2), "Third tab", "Ctrl+3"),
    shortcut!("SelectTab4", Action::SelectIndex(3), "Fourth tab", "Ctrl+4"),
    shortcut!("SelectTab5", Action::SelectIndex(4), "Fifth tab", "Ctrl+5"),
    shortcut!("SelectTab6", Action::SelectIndex(5), "Sixth tab", "Ctrl+6"),
    shortcut!(
        "SelectTab7",
        Action::SelectIndex(6),
        "Seventh tab",
        "Ctrl+7"
    ),
    shortcut!("SelectTab8", Action::SelectIndex(7), "Eighth tab", "Ctrl+8"),
    shortcut!("SelectTab9", Action::SelectIndex(8), "Last tab", "Ctrl+9"),
    shortcut!(SearchTabs, "Search tabs", "Ctrl+Shift+A"),
    shortcut!(Split, "Toggle split view", "Ctrl+\\"),
    shortcut!(NewWindow, "New window", "Ctrl+N"),
    shortcut!(PrivateWindow, "New private window", "Ctrl+Shift+N"),
    shortcut!(CloseWindow, "Close window", "Ctrl+Shift+W"),
    shortcut!(
        FocusAddress,
        "Focus address bar",
        "Ctrl+L",
        "Alt+D",
        "Ctrl+E",
        "Ctrl+K",
        "BrowserSearch"
    ),
    shortcut!(FocusControls, "Focus browser controls", "F6"),
    shortcut!(
        FocusControlsBack,
        "Focus browser controls in reverse",
        "Shift+F6"
    ),
    shortcut!(Translate, "Translate text", "Ctrl+Shift+Y"),
    shortcut!(Back, "Back", "Alt+Left", "BrowserBack"),
    shortcut!(Forward, "Forward", "Alt+Right", "BrowserForward"),
    shortcut!(Home, "Home", "Alt+Home", "BrowserHome"),
    shortcut!(Reload, "Reload", "Ctrl+R", "F5", "BrowserRefresh"),
    shortcut!(
        HardReload,
        "Reload without cached resources",
        "Ctrl+Shift+R",
        "Ctrl+F5"
    ),
    shortcut!(Stop, "Stop loading", "BrowserStop"),
    shortcut!(Escape, "Dismiss or stop loading", "Escape"),
    shortcut!(Find, "Find in page", "Ctrl+F"),
    shortcut!(FindNext, "Find next match", "F3", "Ctrl+G"),
    shortcut!(FindPrevious, "Find previous match", "Shift+F3"),
    shortcut!(History, "History", "Ctrl+H"),
    shortcut!(Downloads, "Downloads", "Ctrl+J"),
    shortcut!(Bookmark, "Bookmark current page", "Ctrl+D"),
    shortcut!(Bookmarks, "Bookmarks", "Ctrl+Shift+O", "BrowserFavorites"),
    shortcut!(
        ToggleBookmarkBar,
        "Show or hide bookmarks bar",
        "Ctrl+Shift+B"
    ),
    shortcut!(ZoomIn, "Zoom in", "Ctrl+Plus"),
    shortcut!(ZoomOut, "Zoom out", "Ctrl+Minus"),
    shortcut!(ZoomReset, "Reset zoom", "Ctrl+0"),
    shortcut!(ImageZoomIn, "Enlarge visible image", "Alt+Plus"),
    shortcut!(ImageZoomOut, "Shrink visible image", "Alt+Minus"),
    shortcut!(ImageZoomReset, "Reset image size", "Alt+0"),
    shortcut!(
        PlayPause,
        "Play or pause media",
        "Ctrl+Shift+Space",
        "MediaPlayPause"
    ),
    shortcut!(
        LightweightPlayer,
        "Toggle lightweight player",
        "Ctrl+Shift+K"
    ),
    shortcut!(
        WebRust2Mse,
        "Open a public link in WebRust2 Servo MSE",
        "Ctrl+Shift+F9"
    ),
    shortcut!(PlaybackStats, "Playback statistics", "Ctrl+Shift+U"),
    shortcut!(Fullscreen, "Toggle full screen", "F11"),
    shortcut!(DevTools, "Developer tools", "F12", "Ctrl+Shift+I"),
    shortcut!(TaskManager, "Browser task manager", "Shift+Escape"),
    shortcut!(FreeMemory, "Free memory now", "Ctrl+Shift+F8"),
    shortcut!(GpuMemory, "GPU and memory", "Ctrl+Shift+G"),
    shortcut!(Print, "Print preview", "Ctrl+P"),
    shortcut!(
        PrintSystemDialog,
        "Print using system dialog",
        "Ctrl+Shift+P"
    ),
    shortcut!(PasteGo, "Paste and go", "Ctrl+Shift+L"),
    shortcut!(Streaming, "Streaming workspace", "Ctrl+Shift+M"),
    shortcut!(SavePage, "Save page", "Ctrl+S"),
    Shortcut {
        id: "OpenExtensionAction",
        action: Action::OpenExtensionAction,
        label: "Open extension action",
        chords: &[],
    },
    Shortcut {
        id: "OpenPasswordManagerExtension",
        action: Action::OpenPasswordManagerExtension,
        label: "Open password manager extension",
        chords: &[],
    },
    shortcut!(ClearData, "Clear browsing data", "Ctrl+Shift+Delete"),
    shortcut!(Menu, "Browser menu", "Alt+F", "Alt+E"),
    shortcut!(Help, "Keyboard shortcuts", "F1"),
];

enum Remap {
    Bind(Chord),
    Disable,
}

fn parse_key(key: &str) -> Option<Key> {
    let key = key.trim().to_ascii_uppercase();
    match key.as_bytes() {
        [digit @ b'0'..=b'9'] => return Some(Key::Digit(u32::from(*digit - b'0'))),
        [letter @ b'A'..=b'Z'] => return Some(Key::Virtual(u32::from(*letter))),
        _ => {}
    }

    if let Some(number) = key
        .strip_prefix('F')
        .and_then(|number| number.parse::<u32>().ok())
    {
        if (1..=24).contains(&number) {
            return Some(Key::Virtual(0x6F + number));
        }
    }

    if let Some(number) = key
        .strip_prefix("NUMPAD")
        .and_then(|number| number.parse::<u32>().ok())
    {
        if number <= 9 {
            return Some(Key::Virtual(VK_NUMPAD0 + number));
        }
    }

    let vk = match key.as_str() {
        "+" | "PLUS" => return Some(Key::Plus),
        "-" | "MINUS" => return Some(Key::Minus),
        "BACKSPACE" => 0x08,
        "TAB" => 0x09,
        "ENTER" | "RETURN" => 0x0D,
        "ESC" | "ESCAPE" => 0x1B,
        "SPACE" | "SPACEBAR" => 0x20,
        "PAGEUP" | "PGUP" => 0x21,
        "PAGEDOWN" | "PGDOWN" | "PGDN" => 0x22,
        "END" => 0x23,
        "HOME" => 0x24,
        "LEFT" | "ARROWLEFT" => 0x25,
        "UP" | "ARROWUP" => 0x26,
        "RIGHT" | "ARROWRIGHT" => 0x27,
        "DOWN" | "ARROWDOWN" => 0x28,
        "INSERT" | "INS" => 0x2D,
        "DELETE" | "DEL" => 0x2E,
        "NUMPADMULTIPLY" => 0x6A,
        "NUMPADADD" | "NUMPADPLUS" => VK_ADD,
        "NUMPADSUBTRACT" | "NUMPADMINUS" => VK_SUBTRACT,
        "NUMPADDECIMAL" => 0x6E,
        "NUMPADDIVIDE" => 0x6F,
        "BROWSERBACK" => 0xA6,
        "BROWSERFORWARD" => 0xA7,
        "BROWSERREFRESH" => 0xA8,
        "BROWSERSTOP" => 0xA9,
        "BROWSERSEARCH" => 0xAA,
        "BROWSERFAVORITES" => 0xAB,
        "BROWSERHOME" => 0xAC,
        "MEDIAPLAYPAUSE" => 0xB3,
        ";" | "SEMICOLON" => 0xBA,
        "=" | "EQUAL" | "EQUALS" => VK_OEM_PLUS,
        "," | "COMMA" => 0xBC,
        "." | "PERIOD" => 0xBE,
        "/" | "SLASH" => 0xBF,
        "`" | "BACKTICK" => 0xC0,
        "[" | "LEFTBRACKET" => 0xDB,
        "\\" | "BACKSLASH" => 0xDC,
        "]" | "RIGHTBRACKET" => 0xDD,
        "'" | "APOSTROPHE" => 0xDE,
        _ => return None,
    };
    Some(Key::Virtual(vk))
}

fn parse_chord(raw: &str) -> Option<Chord> {
    let raw = raw.trim();
    let (modifiers, key) = if raw == "+" {
        (None, "+")
    } else if let Some(prefix) = raw.strip_suffix('+') {
        (Some(prefix.trim_end().strip_suffix('+')?), "+")
    } else if let Some((modifiers, key)) = raw.rsplit_once('+') {
        (Some(modifiers), key)
    } else {
        (None, raw)
    };
    let mut chord = Chord {
        key: parse_key(key)?,
        ctrl: false,
        shift: false,
        alt: false,
    };

    if let Some(modifiers) = modifiers {
        for part in modifiers.split('+') {
            let modifier = match part.trim().to_ascii_uppercase().as_str() {
                "CTRL" | "CONTROL" => &mut chord.ctrl,
                "SHIFT" => &mut chord.shift,
                "ALT" => &mut chord.alt,
                _ => return None,
            };
            if *modifier {
                return None;
            }
            *modifier = true;
        }
    }

    // Windows can report AltGr input as Ctrl+Alt.
    if chord.ctrl && chord.alt {
        return None;
    }
    Some(chord)
}

fn parse_remap(value: &str) -> Option<Remap> {
    let value = value.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("disabled") {
        return Some(Remap::Disable);
    }
    parse_chord(value).map(Remap::Bind)
}

fn action_named(name: &str) -> Option<Action> {
    let name = name.trim();
    SHORTCUTS
        .iter()
        .find(|shortcut| shortcut.id.eq_ignore_ascii_case(name))
        .map(|shortcut| shortcut.action)
        .or_else(|| serde_json::from_value(serde_json::Value::String(name.to_owned())).ok())
}

fn configured_shortcuts(settings: &Settings) -> impl Iterator<Item = (&str, &str, Action, Remap)> {
    settings.shortcuts.iter().filter_map(|(name, value)| {
        let action = action_named(name)?;
        let remap = parse_remap(value)?;
        Some((name.as_str(), value.as_str(), action, remap))
    })
}

fn default_bindings() -> &'static [(Action, Chord)] {
    static BINDINGS: OnceLock<Vec<(Action, Chord)>> = OnceLock::new();
    BINDINGS.get_or_init(|| {
        SHORTCUTS
            .iter()
            .flat_map(|shortcut| {
                shortcut.chords.iter().map(|text| {
                    (
                        shortcut.action,
                        parse_chord(text).expect("valid default shortcut"),
                    )
                })
            })
            .collect()
    })
}

/// Resolve a Windows virtual key and current modifiers to a browser action.
///
/// Each valid remap replaces all default chords for its action. Configured
/// chords take precedence over defaults. Conflicting configured chords use
/// the first matching action name in the settings map's sort order.
pub fn lookup(vk: u32, ctrl: bool, shift: bool, alt: bool, settings: &Settings) -> Option<Action> {
    resolve(vk, ctrl, shift, alt, settings, None)
}

fn resolve(
    vk: u32,
    ctrl: bool,
    shift: bool,
    alt: bool,
    settings: &Settings,
    excluded: Option<Action>,
) -> Option<Action> {
    if ctrl && alt {
        return None;
    }

    let mut replaced = Vec::new();
    for (_, _, action, remap) in configured_shortcuts(settings) {
        if excluded == Some(action) || replaced.contains(&action) {
            continue;
        }
        if let Remap::Bind(chord) = remap {
            if chord.matches(vk, ctrl, shift, alt) {
                return Some(action);
            }
        }
        replaced.push(action);
    }

    default_bindings().iter().find_map(|&(action, chord)| {
        (chord.matches(vk, ctrl, shift, alt)
            && excluded != Some(action)
            && !replaced.contains(&action))
        .then_some(action)
    })
}

/// List action names and labels for the keyboard shortcut editor.
pub fn choices() -> impl Iterator<Item = (&'static str, &'static str)> {
    SHORTCUTS
        .iter()
        .map(|shortcut| (shortcut.id, shortcut.label))
}

/// Check whether Windows uses this key for Alt+numpad entry in a native edit control.
pub fn is_alt_numpad_input(vk: u32, alt: bool) -> bool {
    const VK_NUMPAD9: u32 = VK_NUMPAD0 + 9;
    alt && matches!(vk, VK_NUMPAD0..=VK_NUMPAD9 | VK_ADD)
}

/// Check whether any keyboard variant of this binding overlaps native Alt+numpad entry.
pub fn uses_alt_numpad_input(binding: &str) -> bool {
    parse_chord(binding).is_some_and(|chord| {
        chord
            .key_events()
            .any(|(vk, _)| is_alt_numpad_input(vk, chord.alt))
    })
}

/// Check whether a configuration entry names an action and a supported chord.
pub fn validate(action_name: &str, binding: &str) -> bool {
    action_named(action_name).is_some() && parse_remap(binding).is_some()
}

/// Find an action that already uses the proposed chord.
pub fn conflict(action_name: &str, binding: &str, settings: &Settings) -> Option<String> {
    let action = action_named(action_name)?;
    binding_owner(binding, settings, Some(action)).map(|(_, label)| label)
}

/// Find the first default chord for this action that another action uses.
pub fn default_conflict(action_name: &str, settings: &Settings) -> Option<(&'static str, String)> {
    let action = action_named(action_name)?;
    let shortcut = SHORTCUTS
        .iter()
        .find(|shortcut| shortcut.action == action)?;
    shortcut
        .chords
        .iter()
        .find_map(|&binding| conflict(action_name, binding, settings).map(|owner| (binding, owner)))
}

/// Find the current Astra action for a chord supplied by an extension.
pub fn extension_conflict(binding: &str, settings: &Settings) -> Option<(Action, String)> {
    binding_owner(binding, settings, None)
}

fn binding_owner(
    binding: &str,
    settings: &Settings,
    excluded: Option<Action>,
) -> Option<(Action, String)> {
    let Remap::Bind(chord) = parse_remap(binding)? else {
        return None;
    };
    let occupied = chord
        .key_events()
        .find_map(|(vk, shift)| resolve(vk, chord.ctrl, shift, chord.alt, settings, excluded))?;

    let label = SHORTCUTS
        .iter()
        .find(|shortcut| shortcut.action == occupied)
        .map(|shortcut| shortcut.label.to_owned())
        .or_else(|| {
            configured_shortcuts(settings)
                .find(|(_, _, action, _)| *action == occupied)
                .map(|(name, _, _, _)| name.trim().to_owned())
        })?;
    Some((occupied, label))
}

fn is_active(action: Action, chord: Chord, settings: &Settings) -> bool {
    chord
        .key_events()
        .any(|(vk, shift)| lookup(vk, chord.ctrl, shift, chord.alt, settings) == Some(action))
}

fn active_bindings(action: Action, settings: &Settings) -> impl Iterator<Item = &str> {
    let configured =
        configured_shortcuts(settings).find(|(_, _, candidate, _)| *candidate == action);
    let (remap, defaults) = match configured {
        Some((_, value, _, Remap::Bind(chord))) if is_active(action, chord, settings) => {
            (Some(value.trim()), &[][..])
        }
        Some(_) => (None, &[][..]),
        None => {
            let defaults = SHORTCUTS
                .iter()
                .find(|shortcut| shortcut.action == action)
                .map_or(&[][..], |shortcut| shortcut.chords);
            (None, defaults)
        }
    };
    remap
        .into_iter()
        .chain(defaults.iter().copied().filter(move |text| {
            let chord = parse_chord(text).expect("valid default shortcut");
            is_active(action, chord, settings)
        }))
}

/// Return the primary binding for a menu label, if the action has an active binding.
pub fn display(action: Action, settings: &Settings) -> Option<String> {
    active_bindings(action, settings).next().map(str::to_owned)
}

/// Return the value to show when editing the named action's shortcut.
pub fn effective(action_name: &str, settings: &Settings) -> Option<String> {
    let action = action_named(action_name)?;
    if let Some((_, value, _, remap)) =
        configured_shortcuts(settings).find(|(_, _, candidate, _)| *candidate == action)
    {
        return Some(match remap {
            Remap::Bind(_) => value.trim().to_owned(),
            Remap::Disable => "Disabled".to_owned(),
        });
    }
    display(action, settings).or_else(|| {
        SHORTCUTS
            .iter()
            .find(|shortcut| shortcut.action == action)
            .map(|shortcut| {
                if shortcut.chords.is_empty() {
                    "Unassigned".to_owned()
                } else {
                    SHORTCUT_IN_USE.to_owned()
                }
            })
    })
}

/// Return the default keyboard shortcut reference.
pub fn help() -> String {
    help_for(&Settings::default())
}

/// Return the keyboard shortcut reference with the user's remaps applied.
pub fn help_for(settings: &Settings) -> String {
    let configured: Vec<_> = configured_shortcuts(settings).collect();
    let mut help = String::from("Keyboard shortcuts\n\n");
    for shortcut in SHORTCUTS {
        let active: Vec<_> = active_bindings(shortcut.action, settings).collect();
        let keys = if active.is_empty() {
            match configured
                .iter()
                .find(|(_, _, action, _)| *action == shortcut.action)
            {
                Some((_, _, _, Remap::Disable)) => "Disabled".to_owned(),
                None if shortcut.chords.is_empty() => "Unassigned".to_owned(),
                _ => SHORTCUT_IN_USE.to_owned(),
            }
        } else {
            active.join(", ")
        };
        let _ = writeln!(help, "{}  ({})    {}", shortcut.label, shortcut.id, keys);
    }
    for (name, value, action, remap) in configured {
        if !SHORTCUTS.iter().any(|shortcut| shortcut.action == action) {
            let keys = match remap {
                Remap::Bind(chord) if is_active(action, chord, settings) => value.trim(),
                Remap::Bind(_) => SHORTCUT_IN_USE,
                Remap::Disable => "Disabled",
            };
            let _ = writeln!(help, "{name}    {keys}");
        }
    }
    help.push_str("\nSet a shortcut using its action name and a key combination such as Ctrl+Shift+G. Enter Disabled to remove the binding.");
    help
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_up_standard_browser_accelerators() {
        let settings = Settings::default();
        let cases = [
            (u32::from(b'T'), true, false, false, Action::NewTab),
            (u32::from(b'W'), true, false, false, Action::CloseTab),
            (u32::from(b'T'), true, true, false, Action::Reopen),
            (0x09, true, false, false, Action::NextTab),
            (0xdc, true, false, false, Action::Split),
            (0x09, true, true, false, Action::PrevTab),
            (u32::from(b'L'), true, false, false, Action::FocusAddress),
            (u32::from(b'N'), true, false, false, Action::NewWindow),
            (u32::from(b'N'), true, true, false, Action::PrivateWindow),
            (u32::from(b'W'), true, true, false, Action::CloseWindow),
            (u32::from(b'F'), true, false, false, Action::Find),
            (0x72, false, false, false, Action::FindNext),
            (0x72, false, true, false, Action::FindPrevious),
            (0x78, true, true, false, Action::WebRust2Mse),
            (u32::from(b'G'), true, false, false, Action::FindNext),
            (u32::from(b'G'), true, true, false, Action::GpuMemory),
            (u32::from(b'P'), true, false, false, Action::Print),
            (
                u32::from(b'P'),
                true,
                true,
                false,
                Action::PrintSystemDialog,
            ),
            (u32::from(b'H'), true, false, false, Action::History),
            (u32::from(b'J'), true, false, false, Action::Downloads),
            (u32::from(b'D'), true, false, false, Action::Bookmark),
            (VK_OEM_PLUS, true, false, false, Action::ZoomIn),
            (VK_OEM_PLUS, true, true, false, Action::ZoomIn),
            (VK_ADD, true, false, false, Action::ZoomIn),
            (VK_OEM_MINUS, true, false, false, Action::ZoomOut),
            (VK_SUBTRACT, true, false, false, Action::ZoomOut),
            (u32::from(b'0'), true, false, false, Action::ZoomReset),
            (VK_NUMPAD0, true, false, false, Action::ZoomReset),
            (0x74, false, false, false, Action::Reload),
            (0x74, true, false, false, Action::HardReload),
            (0x7A, false, false, false, Action::Fullscreen),
            (0x7B, false, false, false, Action::DevTools),
            (0x25, false, false, true, Action::Back),
            (0xA7, false, false, false, Action::Forward),
            (0xB3, false, false, false, Action::PlayPause),
            (0x20, true, true, false, Action::PlayPause),
            (0x55, true, true, false, Action::PlaybackStats),
            (0xBB, false, true, true, Action::ImageZoomIn),
            (0xBD, false, false, true, Action::ImageZoomOut),
            (0x30, false, false, true, Action::ImageZoomReset),
        ];
        for (vk, ctrl, shift, alt, action) in cases {
            assert_eq!(lookup(vk, ctrl, shift, alt, &settings), Some(action));
        }
        for index in 0..9 {
            let vk = u32::from(b'1') + index;
            assert_eq!(
                lookup(vk, true, false, false, &settings),
                Some(Action::SelectIndex(index as usize))
            );
        }
        assert_eq!(lookup(u32::from(b'R'), true, false, true, &settings), None);
        assert_eq!(
            lookup(u32::from(b'T'), false, false, false, &settings),
            None
        );
    }

    #[test]
    fn remaps_replace_aliases_and_take_priority() {
        let mut settings = Settings::default();
        settings
            .shortcuts
            .insert("FocusAddress".into(), " Ctrl + H ".into());
        settings
            .shortcuts
            .insert("NewTab".into(), "Disabled".into());
        settings
            .shortcuts
            .insert("Mute".into(), "Control + Shift + Y".into());
        settings
            .shortcuts
            .insert("Reload".into(), "Ctrl+Ctrl+Y".into());
        settings
            .shortcuts
            .insert("SelectTab9".into(), "Alt+9".into());

        assert_eq!(
            lookup(u32::from(b'H'), true, false, false, &settings),
            Some(Action::FocusAddress)
        );
        assert_eq!(lookup(u32::from(b'L'), true, false, false, &settings), None);
        assert_eq!(lookup(u32::from(b'D'), false, false, true, &settings), None);
        // F6 now navigates controls independently of the address shortcut.
        assert_eq!(
            lookup(0x75, false, false, false, &settings),
            Some(Action::FocusControls)
        );
        assert_eq!(
            lookup(0x75, false, true, false, &settings),
            Some(Action::FocusControlsBack)
        );
        assert_eq!(lookup(u32::from(b'T'), true, false, false, &settings), None);
        assert_eq!(
            lookup(u32::from(b'Y'), true, true, false, &settings),
            Some(Action::Mute)
        );
        assert_eq!(
            lookup(0x74, false, false, false, &settings),
            Some(Action::Reload)
        );
        assert_eq!(lookup(u32::from(b'9'), true, false, false, &settings), None);
        assert_eq!(
            lookup(u32::from(b'9'), false, false, true, &settings),
            Some(Action::SelectIndex(8))
        );

        let help = help_for(&settings);
        assert!(help.contains("Focus address bar  (FocusAddress)    Ctrl + H"));
        assert!(help.contains("New tab  (NewTab)    Disabled"));
        assert!(help.contains("History  (History)    In use by another action"));
        assert!(help.contains("Mute    Control + Shift + Y"));
        assert_eq!(
            display(Action::FocusAddress, &settings).as_deref(),
            Some("Ctrl + H")
        );
        assert_eq!(display(Action::History, &settings), None);
        assert_eq!(effective("NewTab", &settings).as_deref(), Some("Disabled"));
        assert_eq!(
            conflict("Find", "Ctrl+H", &settings).as_deref(),
            Some("Focus address bar")
        );
        assert_eq!(conflict("ZoomIn", "Ctrl+Shift+Equals", &settings), None);
        assert_eq!(
            conflict("FocusAddress", "Ctrl+NumpadAdd", &settings).as_deref(),
            Some("Zoom in")
        );
    }

    #[test]
    fn editor_reports_conflicts_when_restoring_a_default_binding() {
        let mut settings = Settings::default();
        settings
            .shortcuts
            .insert("History".into(), "Ctrl+Shift+F7".into());
        assert_eq!(conflict("Find", "Ctrl+H", &settings), None);
        settings.shortcuts.insert("Find".into(), "Ctrl+H".into());
        assert_eq!(
            effective("History", &settings).as_deref(),
            Some("Ctrl+Shift+F7")
        );

        settings.shortcuts.remove("History");
        assert_eq!(
            effective("History", &settings).as_deref(),
            Some(SHORTCUT_IN_USE)
        );
        assert_eq!(display(Action::History, &settings), None);
        assert_eq!(
            lookup(0x48, true, false, false, &settings),
            Some(Action::Find)
        );

        settings.shortcuts.insert("Find".into(), "F3".into());
        assert_eq!(effective("FindNext", &settings).as_deref(), Some("Ctrl+G"));
        assert_eq!(effective("History", &settings).as_deref(), Some("Ctrl+H"));
    }

    #[test]
    fn extension_action_has_an_optional_shortcut_without_taking_paste_and_go() {
        let mut settings = Settings::default();
        assert_eq!(
            effective("OpenExtensionAction", &settings).as_deref(),
            Some("Unassigned")
        );
        assert_eq!(display(Action::OpenExtensionAction, &settings), None);
        assert!(help_for(&settings)
            .contains("Open extension action  (OpenExtensionAction)    Unassigned"));
        assert_eq!(
            conflict("OpenExtensionAction", "Ctrl+Shift+L", &settings).as_deref(),
            Some("Paste and go")
        );

        settings
            .shortcuts
            .insert("OpenExtensionAction".into(), "Ctrl+Shift+F7".into());
        assert_eq!(
            lookup(0x76, true, true, false, &settings),
            Some(Action::OpenExtensionAction)
        );
        assert_eq!(
            lookup(u32::from(b'L'), true, true, false, &settings),
            Some(Action::PasteGo)
        );
        settings
            .shortcuts
            .insert("PasteGo".into(), "Disabled".into());
        assert_eq!(lookup(u32::from(b'L'), true, true, false, &settings), None);
    }

    #[test]
    fn password_manager_picker_can_use_the_remapped_translate_chord() {
        let mut settings = Settings::default();
        let picker = "OpenPasswordManagerExtension";
        assert_eq!(effective(picker, &settings).as_deref(), Some("Unassigned"));
        assert_eq!(
            conflict(picker, "Ctrl+Shift+Y", &settings).as_deref(),
            Some("Translate text")
        );
        settings
            .shortcuts
            .insert("Translate".into(), "Disabled".into());
        assert_eq!(conflict(picker, "Ctrl+Shift+Y", &settings), None);
        settings
            .shortcuts
            .insert(picker.into(), "Ctrl+Shift+Y".into());
        assert_eq!(
            lookup(u32::from(b'Y'), true, true, false, &settings),
            Some(Action::OpenPasswordManagerExtension)
        );
    }

    #[test]
    fn parses_plus_and_preserves_altgr_input() {
        let chord = parse_chord("Control + +").unwrap();
        assert!(chord.matches(VK_OEM_PLUS, true, true, false));
        assert!(chord.matches(VK_ADD, true, false, false));
        assert!(parse_chord("Ctrl+Alt+E").is_none());
        assert!(parse_chord("Ctrl++T").is_none());
        assert!(parse_chord("+T").is_none());
        assert!(parse_chord("++").is_none());
        assert!(parse_chord("Ctrl+F25").is_none());
        assert!(help().contains("Ctrl+Plus"));
    }
}
