//! A frame and its Win32 surfaces share a resolved theme, with neutral settings colors.
//! All exported colors here are COLORREFs, including user-defined accents.
use crate::paint::Palette;
use model::Settings;
use std::{cell::RefCell, collections::HashMap};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HWND},
        UI::WindowsAndMessaging::{
            GetAncestor, GetPropW, IsChild, RemovePropW, SetPropW, GA_ROOTOWNER,
        },
    },
};

const SETTINGS_PALETTE: PCWSTR = w!("Astra.SettingsPalette");

thread_local! {
    static FRAMES: RefCell<HashMap<HWND, Theme>> = RefCell::new(HashMap::new());
    static SETTINGS_WINDOWS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    static DEFAULT_SETTINGS: Settings = Settings::default();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub dark: bool,
    pub high: bool,
    pub tray: COLORREF,
    pub surface: COLORREF,
    pub field: COLORREF,
    pub text: COLORREF,
    pub muted: COLORREF,
    pub edge: COLORREF,
    pub accent: COLORREF,
    pub hover: COLORREF,
    pub hover_text: COLORREF,
    pub selected: COLORREF,
    pub selected_text: COLORREF,
    pub primary: COLORREF,
    pub primary_text: COLORREF,
}

fn color(rgb: u32) -> COLORREF {
    rgb.swap_bytes() >> 8
}

fn tint(base: u32, accent: u32, amount: u32) -> u32 {
    let channel = |shift: u32| {
        let a = (base >> shift) & 255;
        let b = (accent >> shift) & 255;
        ((a * (100 - amount) + b * amount + 50) / 100) << shift
    };
    channel(0) | channel(8) | channel(16)
}

// The user may choose any accent, including almost-white and almost-black.
fn light_ink(background: u32) -> bool {
    let linear = |shift: u32| {
        let c = ((background >> shift) & 255) as f32 / 255.;
        if c < 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    // Crossing point for the contrast ratios of black and white.
    0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0) < 0.17913
}

impl Theme {
    pub fn from_settings(settings: &Settings, private: bool) -> Self {
        Self::from_palette(Palette::new(settings, private, crate::high_contrast()))
    }

    pub(crate) fn from_palette(p: Palette) -> Self {
        let selected = if p.high {
            p.hover
        } else {
            tint(p.surface, p.accent, if p.dark { 24 } else { 14 })
        };
        let (primary, primary_text) = if p.high {
            (p.hover, p.hover_text)
        } else {
            // Keep the action visible even if the chosen color matches the surface.
            let fill = if light_ink(p.accent) == light_ink(p.surface) {
                tint(p.accent, p.ink, 36)
            } else {
                p.accent
            };
            (fill, if light_ink(fill) { 0xffffff } else { 0x000000 })
        };
        Self {
            dark: p.dark,
            high: p.high,
            tray: color(p.tray),
            surface: color(p.surface),
            field: color(p.field),
            text: color(p.ink),
            muted: color(p.sub),
            edge: color(p.edge),
            accent: color(p.accent),
            hover: color(p.hover),
            hover_text: color(p.hover_text),
            selected: color(selected),
            selected_text: color(if p.high { p.hover_text } else { p.ink }),
            primary: color(primary),
            primary_text: color(primary_text),
        }
    }

    fn settings_palette(self) -> Self {
        if self.high {
            return self;
        }

        let mut theme = if self.dark {
            Self {
                tray: color(0x242529),
                surface: color(0x2d2e33),
                field: color(0x1d1e22),
                text: color(0xf4f4f5),
                muted: color(0xbfc1c8),
                edge: color(0x484a52),
                hover: color(0x373940),
                selected: color(0x42454d),
                ..self
            }
        } else {
            Self {
                tray: color(0xf2f3f5),
                surface: color(0xffffff),
                field: color(0xf8f9fa),
                text: color(0x20242c),
                muted: color(0x535a64),
                edge: color(0xd4d7dc),
                hover: color(0xeceef1),
                selected: color(0xe2e5ea),
                ..self
            }
        };
        theme.hover_text = theme.text;
        theme.selected_text = theme.text;
        theme
    }

    /// Read the owning browser's current palette, applying settings colors to the panel and its children.
    #[expect(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND is an opaque lookup key and never a Rust object pointer"
    )]
    pub fn for_window(hwnd: HWND) -> Self {
        // SAFETY: GetAncestor only looks up the opaque handle. A missing or
        // already destroyed window yields null. Do not borrow across Win32.
        let owner = if hwnd.is_null() {
            hwnd
        } else {
            unsafe { GetAncestor(hwnd, GA_ROOTOWNER) }
        };
        let theme = FRAMES
            .with(|frames| {
                let map = frames.borrow();
                map.get(&hwnd).or_else(|| map.get(&owner)).copied()
            })
            .unwrap_or_else(|| {
                DEFAULT_SETTINGS.with(|settings| Self::from_settings(settings, false))
            });
        if !theme.high
            && !hwnd.is_null()
            && SETTINGS_WINDOWS.with(|windows| {
                windows.borrow().iter().copied().any(|panel| {
                    // SAFETY: These read-only lookups use opaque handles and do not send messages.
                    // The property belongs to the window instance even if the numeric handle is reused.
                    unsafe {
                        (hwnd == panel || IsChild(panel, hwnd) != 0)
                            && GetPropW(panel, SETTINGS_PALETTE) == panel
                    }
                })
            })
        {
            theme.settings_palette()
        } else {
            theme
        }
    }

    /// Call on the panel's UI thread before installing its themed controls.
    #[expect(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND is an opaque window handle and an identity marker"
    )]
    pub fn register_settings(hwnd: HWND) {
        // SAFETY: SetPropW looks up the opaque handle and stores it as an opaque value.
        if !hwnd.is_null() && unsafe { SetPropW(hwnd, SETTINGS_PALETTE, hwnd) } != 0 {
            SETTINGS_WINDOWS.with_borrow_mut(|windows| {
                if !windows.contains(&hwnd) {
                    windows.push(hwnd);
                }
            });
        }
    }

    /// Call during `WM_NCDESTROY` on the same UI thread that registered the panel.
    #[expect(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND is an opaque window handle and never dereferenced"
    )]
    pub fn forget_settings(hwnd: HWND) {
        if !hwnd.is_null() {
            // SAFETY: RemovePropW looks up the opaque handle and returns the discarded marker.
            unsafe { RemovePropW(hwnd, SETTINGS_PALETTE) };
            SETTINGS_WINDOWS.with_borrow_mut(|windows| windows.retain(|&panel| panel != hwnd));
        }
    }

    pub fn register(self, frame: HWND) {
        if !frame.is_null() {
            FRAMES.with(|frames| frames.borrow_mut().insert(frame, self));
        }
    }

    pub fn forget(frame: HWND) {
        FRAMES.with(|frames| frames.borrow_mut().remove(&frame));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_palette_channels_and_action_contrast() {
        assert_eq!(color(0x1560df), 0xdf6015);
        for mode in ["light", "dark"] {
            for accent in [0, 0xffffff, 0x4462ba, 0x00ff0a] {
                let settings = Settings {
                    theme: mode.into(),
                    accent,
                    ..Default::default()
                };
                let theme = Theme::from_palette(Palette::new(&settings, false, false));
                assert_ne!(theme.selected, theme.selected_text);
                assert_eq!(
                    theme.primary_text == 0xffffff,
                    light_ink(color(theme.primary))
                );
                assert_ne!(theme.primary, theme.surface);
            }
        }
    }

    #[test]
    fn high_contrast_uses_the_system_selection_pair_without_tinting() {
        let p = Palette::new(&Settings::default(), true, true);
        let t = Theme::from_palette(p);
        assert_eq!((t.primary, t.primary_text), (t.hover, t.hover_text));
        assert_eq!((t.selected, t.selected_text), (t.hover, t.hover_text));
        assert_eq!(t.settings_palette(), t);
    }

    #[test]
    fn settings_palette_changes_neutrals_and_inherits_frame_accent() {
        for (mode, tray, surface, field, edge, hover, selected, muted) in [
            (
                "dark", 0x242529, 0x2d2e33, 0x1d1e22, 0x484a52, 0x373940, 0x42454d, 0xbfc1c8,
            ),
            (
                "light", 0xf2f3f5, 0xffffff, 0xf8f9fa, 0xd4d7dc, 0xeceef1, 0xe2e5ea, 0x535a64,
            ),
        ] {
            let settings = Settings {
                theme: mode.into(),
                accent: 0x1560df,
                ..Default::default()
            };
            let frame = Theme::from_palette(Palette::new(&settings, false, false));
            let panel = frame.settings_palette();
            assert_eq!(panel.dark, frame.dark);
            assert_eq!(panel.accent, frame.accent);
            assert_eq!(
                (panel.primary, panel.primary_text),
                (frame.primary, frame.primary_text)
            );
            assert_eq!(
                [
                    panel.tray,
                    panel.surface,
                    panel.field,
                    panel.edge,
                    panel.hover,
                    panel.selected,
                    panel.muted
                ],
                [tray, surface, field, edge, hover, selected, muted].map(color)
            );
            assert_eq!(panel.hover_text, panel.text);
            assert_eq!(panel.selected_text, panel.text);
        }
    }
}
