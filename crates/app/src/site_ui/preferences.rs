//! Site settings backed by the current Astra and WebView2 profiles.

use std::{collections::BTreeSet, rc::Rc};

use engine::{privacy, DocumentStamp};
use model::Settings;
use ui::dialog::{ask, choose_with_description, info, pick_with_selection};

use super::{permission_status, Site};
use crate::settings::zoom_percent;

const NOTIFICATIONS: &[&str] = &["Notifications"];
const AUTOPLAY: &[&str] = &["Autoplay"];

#[derive(Clone, Copy)]
pub(crate) enum SiteSetting {
    Zoom(Option<f64>),
    PopupException(bool),
    WindowedFullscreen(bool),
}

impl SiteSetting {
    pub(crate) fn is_valid(self) -> bool {
        match self {
            Self::Zoom(zoom) => zoom.is_none_or(|factor| (0.25..=5.0).contains(&factor)),
            Self::PopupException(_) | Self::WindowedFullscreen(_) => true,
        }
    }

    /// Apply a single preference and return its previous value for rollback.
    pub(crate) fn replace(self, settings: &mut Settings, origin: &str) -> Option<Self> {
        match self {
            Self::Zoom(zoom) => {
                let previous = settings.zoom.get(origin).copied();
                if zoom == previous {
                    return None;
                }
                if let Some(factor) = zoom {
                    settings.zoom.insert(origin.to_owned(), factor);
                } else {
                    settings.zoom.remove(origin);
                }
                Some(Self::Zoom(previous))
            }
            Self::PopupException(allow) => {
                set_exception(&mut settings.popup_exceptions, origin, allow)
                    .map(Self::PopupException)
            }
            Self::WindowedFullscreen(keep) => {
                set_exception(&mut settings.windowed_fullscreen_sites, origin, keep)
                    .map(Self::WindowedFullscreen)
            }
        }
    }
}

fn set_exception(sites: &mut BTreeSet<String>, origin: &str, enabled: bool) -> Option<bool> {
    let changed = if enabled {
        sites.insert(origin.to_owned())
    } else {
        sites.remove(origin)
    };
    changed.then_some(!enabled)
}

#[derive(Clone)]
pub(crate) struct SiteSettings {
    zoom: f64,
    default_zoom: f64,
    has_zoom_override: bool,
    block_popups: bool,
    popup_exception: bool,
    windowed_fullscreen: bool,
    document: DocumentStamp,
    set_value: Rc<dyn Fn(SiteSetting, DocumentStamp)>,
}

impl SiteSettings {
    pub(crate) fn new(
        settings: &Settings,
        origin: &str,
        document: DocumentStamp,
        set_value: Rc<dyn Fn(SiteSetting, DocumentStamp)>,
    ) -> Self {
        Self {
            zoom: settings.page_zoom(origin),
            default_zoom: settings.default_zoom,
            has_zoom_override: settings.zoom.contains_key(origin),
            block_popups: settings.block_popups,
            popup_exception: settings.popup_exceptions.contains(origin),
            windowed_fullscreen: settings.windowed_fullscreen_sites.contains(origin),
            document,
            set_value,
        }
    }

    fn browser_popup_setting(&self) -> &'static str {
        if self.block_popups {
            "Block automatic pop-ups"
        } else {
            "Allow automatic pop-ups"
        }
    }

    fn choose_zoom(&self, site: &Site) -> Option<SiteSetting> {
        let default = format!("Use browser default ({}%)", zoom_percent(self.default_zoom));
        let selection = if self.has_zoom_override { 1 } else { 0 };
        let title = format!("Page zoom · {}", site.origin);
        let choices = [default, "Set a custom percentage…".into()];
        match pick_with_selection(site.hwnd, &title, &choices, Some(selection))? {
            0 => Some(SiteSetting::Zoom(None)),
            _ => {
                let prompt = "Enter a zoom percentage from 25 to 500.";
                let mut text = zoom_percent(self.zoom);
                loop {
                    text = ask(site.hwnd, &title, prompt, &text)?;
                    let percent = text.trim();
                    let percent = percent.strip_suffix('%').unwrap_or(percent).trim_end();
                    // Keep the exact factor when the displayed value is selected.
                    if percent == zoom_percent(self.zoom) {
                        return Some(SiteSetting::Zoom(Some(self.zoom)));
                    }
                    if let Some(factor) = percent
                        .parse::<f64>()
                        .ok()
                        .map(|percent| percent / 100.0)
                        .filter(|factor| (0.25..=5.0).contains(factor))
                    {
                        return Some(SiteSetting::Zoom(Some(factor)));
                    }
                    info(site.hwnd, &title, prompt);
                }
            }
        }
    }

    fn choose_popup(&self, site: &Site) -> Option<SiteSetting> {
        let choices = [
            format!("Use browser setting · {}", self.browser_popup_setting()),
            "Allow automatic pop-ups from this site".into(),
        ];
        let title = format!("Pop-ups · {}", site.origin);
        pick_with_selection(
            site.hwnd,
            &title,
            &choices,
            Some(usize::from(self.popup_exception)),
        )
        .map(|index| SiteSetting::PopupException(index == 1))
    }

    fn choose_fullscreen(&self, site: &Site) -> Option<SiteSetting> {
        let choices = [
            "Fill the monitor".into(),
            "Keep browser controls visible".into(),
        ];
        let title = format!("Page fullscreen · {}", site.origin);
        pick_with_selection(
            site.hwnd,
            &title,
            &choices,
            Some(usize::from(self.windowed_fullscreen)),
        )
        .map(|index| SiteSetting::WindowedFullscreen(index == 1))
    }
}

impl Site {
    pub(super) fn site_settings(self) {
        let Some(settings) = self.settings.clone() else {
            return;
        };
        if !settings.document.is_current() {
            return self.show_changed();
        }
        let app = self.clone();
        privacy::permissions(&self.core, &self.origin, move |states| {
            app.defer(move |site| site.choose_site_setting(&settings, states.as_deref()));
        });
    }

    fn choose_site_setting(self, settings: &SiteSettings, states: Option<&[(String, String)]>) {
        if !settings.document.is_current() {
            return self.show_changed();
        }
        if self.checked_source().is_none() {
            return;
        }
        let popup = if settings.popup_exception {
            "Allow automatic pop-ups"
        } else {
            settings.browser_popup_setting()
        };
        let zoom_scope = if settings.has_zoom_override {
            "this site"
        } else {
            "browser default"
        };
        let notifications = permission_status(states, NOTIFICATIONS[0]);
        let autoplay = permission_status(states, AUTOPLAY[0]);
        let fullscreen = if settings.windowed_fullscreen {
            "Keep browser controls visible"
        } else {
            "Fill the monitor"
        };
        let rows = [
            format!(
                "Page zoom · {}% ({zoom_scope})",
                zoom_percent(settings.zoom)
            ),
            format!("Pop-ups · {popup}"),
            format!("Notifications · {notifications}"),
            format!("Page fullscreen · {fullscreen}"),
            format!("Autoplay · {autoplay}"),
        ];
        let Some(index) = choose_with_description(self.hwnd, "Site settings", &self.origin, &rows)
        else {
            return;
        };
        if !settings.document.is_current() {
            return self.show_changed();
        }
        let change = match index {
            0 => settings.choose_zoom(&self),
            1 => settings.choose_popup(&self),
            2 | 4 => {
                let kinds = if index == 2 { NOTIFICATIONS } else { AUTOPLAY };
                return self.choose_permission_value(
                    kinds,
                    states,
                    Some(settings.document.clone()),
                );
            }
            3 => settings.choose_fullscreen(&self),
            _ => None,
        };
        if let Some(change) = change {
            if !settings.document.is_current() {
                return self.show_changed();
            }
            if self.checked_source().is_some() {
                (settings.set_value)(change, settings.document.clone());
            }
        }
    }
}
