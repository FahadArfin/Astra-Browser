//! A frame and all its owned Win32 surfaces share one resolved theme.
//! All exported colors here are COLORREFs, including user-defined accents.
use crate::paint::Palette;
use model::Settings;
use std::{cell::RefCell, collections::HashMap};
use windows_sys::Win32::{
    Foundation::{COLORREF, HWND},
    UI::WindowsAndMessaging::{GetAncestor, GA_ROOTOWNER},
};

thread_local! {
    static FRAMES: RefCell<HashMap<HWND, Theme>> = RefCell::new(HashMap::new());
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

    /// Read the owning browser's palette, including for nested popups or child edits.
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
        FRAMES
            .with(|frames| {
                let map = frames.borrow();
                map.get(&hwnd).or_else(|| map.get(&owner)).copied()
            })
            .unwrap_or_else(|| Self::from_settings(&Settings::default(), false))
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
    }
}
