use std::cell::{Cell, RefCell};
use std::rc::Rc;

use engine::DocumentStamp;
use model::{PageTheme, Settings};
use ui::dialog;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use webview2_com::{
    take_pwstr, CallDevToolsProtocolMethodCompletedHandler, NavigationStartingEventHandler,
};
use windows::core::BOOL;
use windows::core::{w, PCWSTR, PWSTR};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;

use crate::{queue, App, Msg};

pub(super) const OPTIONS: &[(&str, PageTheme)] = &[
    ("Match browser theme", PageTheme::MatchBrowser),
    ("Follow system", PageTheme::System),
    ("Light", PageTheme::Light),
    ("Dark", PageTheme::Dark),
];

const TITLE: &str = "Page and site appearance";

pub(super) fn prefers_dark(settings: &Settings) -> bool {
    match settings.page_theme {
        PageTheme::MatchBrowser => ui::dark(settings),
        PageTheme::System => ui::system_dark(),
        PageTheme::Light => false,
        PageTheme::Dark => true,
    }
}

fn same_site(origin: &str, url: &str) -> bool {
    !origin.is_empty() && model::navigation::origin(url) == origin
}

fn view_origin(core: &ICoreWebView2) -> Option<String> {
    let mut source = PWSTR::null();
    let read = unsafe { core.Source(&mut source) };
    let source = take_pwstr(source);
    let origin = model::navigation::origin(&source);
    (read.is_ok() && !origin.is_empty()).then_some(origin)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Scheme {
    #[default]
    Profile,
    Light,
    Dark,
    AutoDark,
}

impl Scheme {
    fn command(self, current: Self) -> (PCWSTR, PCWSTR) {
        let media = w!("Emulation.setEmulatedMedia");
        let auto_dark = w!("Emulation.setAutoDarkModeOverride");
        match self {
            Self::Profile if current == Self::AutoDark => (auto_dark, w!("{}")),
            Self::Profile => (media, w!(r#"{"features":[]}"#)),
            Self::Light => (
                media,
                w!(r#"{"features":[{"name":"prefers-color-scheme","value":"light"}]}"#),
            ),
            Self::Dark => (
                media,
                w!(r#"{"features":[{"name":"prefers-color-scheme","value":"dark"}]}"#),
            ),
            Self::AutoDark => (auto_dark, w!(r#"{"enabled":true}"#)),
        }
    }
}

pub(super) struct Override(Rc<State>);

struct State {
    listener: RefCell<Option<NavigationListener>>,
    site: RefCell<Option<Rc<str>>>,
    pending_site: RefCell<Option<Rc<str>>>,
    applied: Cell<Scheme>,
    pending: Cell<bool>,
    reset: Cell<bool>,
    hwnd: Cell<HWND>,
}

#[derive(Clone)]
struct Selection {
    scheme: Scheme,
    document: DocumentStamp,
    site: Option<Rc<str>>,
}

struct NavigationListener {
    core: ICoreWebView2,
    token: i64,
}

impl Drop for NavigationListener {
    fn drop(&mut self) {
        let _ = unsafe { self.core.remove_NavigationStarting(self.token) };
    }
}

impl Override {
    fn new(hwnd: HWND) -> Self {
        Self(Rc::new(State {
            listener: RefCell::new(None),
            site: RefCell::new(None),
            pending_site: RefCell::new(None),
            applied: Cell::new(Scheme::Profile),
            pending: Cell::new(false),
            reset: Cell::new(false),
            hwnd: Cell::new(hwnd),
        }))
    }
}

impl State {
    fn watch_navigation(self: &Rc<Self>, core: &ICoreWebView2) -> windows::core::Result<()> {
        if self.listener.borrow().is_some() {
            return Ok(());
        }
        let weak = Rc::downgrade(self);
        let listener = NavigationStartingEventHandler::create(Box::new(move |_, args| {
            let (Some(state), Some(args)) = (weak.upgrade(), args) else {
                return Ok(());
            };
            if state.reset.get() || (!state.pending.get() && state.applied.get() == Scheme::Profile)
            {
                return Ok(());
            }
            let mut canceled = BOOL::default();
            if unsafe { args.Cancel(&mut canceled) }.is_ok() && !canceled.as_bool() {
                let scope = if state.pending.get() {
                    state.pending_site.borrow()
                } else {
                    state.site.borrow()
                };
                if scope.as_deref().is_some_and(|site| {
                    let mut uri = PWSTR::null();
                    let read = unsafe { args.Uri(&mut uri) };
                    let uri = take_pwstr(uri);
                    read.is_ok() && same_site(site, &uri)
                }) {
                    return Ok(());
                }
                state.reset.set(true);
                if !state.pending.get() {
                    state.queue_reset();
                }
            }
            Ok(())
        }));
        let mut token = 0;
        unsafe { core.add_NavigationStarting(&listener, &mut token)? };
        *self.listener.borrow_mut() = Some(NavigationListener {
            core: core.clone(),
            token,
        });
        Ok(())
    }

    fn queue_reset(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        queue(Msg::Exec(Box::new(move || {
            if let Some(state) = weak.upgrade() {
                if !state.pending.get()
                    && state.reset.replace(false)
                    && state.applied.get() != Scheme::Profile
                {
                    drop(state.site.take());
                    state.apply(None);
                }
            }
        })));
    }

    fn apply(self: &Rc<Self>, selection: Option<Selection>) {
        let Some(core) = self
            .listener
            .borrow()
            .as_ref()
            .map(|listener| listener.core.clone())
        else {
            return;
        };
        let choice = selection
            .as_ref()
            .map_or(Scheme::Profile, |selection| selection.scheme);
        let current = self.applied.get();
        // Clear the existing override before switching between independent
        // CDP controls. Each completed step leaves a known appearance.
        let scheme = match (current, choice) {
            (Scheme::AutoDark, Scheme::Light | Scheme::Dark)
            | (Scheme::Light | Scheme::Dark, Scheme::AutoDark) => Scheme::Profile,
            _ => choice,
        };
        let (method, parameters) = scheme.command(current);
        *self.pending_site.borrow_mut() = selection.as_ref().and_then(|item| item.site.clone());
        self.pending.set(true);
        let weak = Rc::downgrade(self);
        let requested = selection.clone();
        let completed =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, body| {
                if let Some(state) = weak.upgrade() {
                    let success = status.is_ok()
                        && serde_json::from_str::<serde_json::Value>(&body).is_ok_and(|value| {
                            value
                                .as_object()
                                .is_some_and(|result| !result.contains_key("error"))
                        });
                    state.finish(scheme, choice, success, requested);
                }
                Ok(())
            }));
        // WebView2 CDP calls can complete out of order. Start a reset only
        // after the user's in-flight selection completes.
        if unsafe { core.CallDevToolsProtocolMethod(method, parameters, &completed) }.is_err() {
            self.finish(scheme, choice, false, selection);
        }
    }

    fn finish(
        self: &Rc<Self>,
        scheme: Scheme,
        choice: Scheme,
        success: bool,
        selection: Option<Selection>,
    ) {
        self.pending.set(false);
        drop(self.pending_site.take());
        if success {
            self.applied.set(scheme);
            if scheme == choice {
                *self.site.borrow_mut() = selection.and_then(|selection| selection.site);
            } else {
                drop(self.site.take());
                if !self.reset.get()
                    && selection
                        .as_ref()
                        .is_some_and(|selection| self.selection_is_current(selection))
                {
                    self.apply(selection);
                    return;
                }
            }
        } else {
            // The pending site scope may have let a navigation preserve the
            // previous renderer setting. A failed switch cannot extend a page override.
            if self.site.borrow().is_none()
                && selection.as_ref().is_some_and(|selection| {
                    selection.site.is_some() && !selection.document.is_current()
                })
            {
                self.reset.set(true);
            }
            let weak = Rc::downgrade(self);
            queue(Msg::Exec(Box::new(move || {
                if let Some(state) = weak.upgrade() {
                    let hwnd = state.hwnd.get();
                    if selection
                        .as_ref()
                        .is_none_or(|selection| selection.document.is_current())
                        && unsafe { IsWindow(hwnd) } != 0
                    {
                        let text = if scheme == Scheme::AutoDark {
                            "WebView2 could not enable automatic darkening. The profile appearance is active."
                        } else if selection.is_some() {
                            "WebView2 could not apply the selected appearance."
                        } else {
                            "WebView2 could not restore the profile appearance. Choose Use profile default or close the tab to clear the override."
                        };
                        dialog::info(hwnd, TITLE, text);
                    }
                }
            })));
        }
        if self.applied.get() == Scheme::Profile {
            self.reset.set(false);
            drop(self.listener.take());
        } else if self.reset.get() {
            self.queue_reset();
        }
    }

    fn selection_is_current(&self, selection: &Selection) -> bool {
        selection.document.is_current()
            || selection.site.as_deref().is_some_and(|selected_site| {
                // A navigation invalidates the document stamp. The site's
                // explicit scope remains valid if the view still has that origin.
                self.listener
                    .borrow()
                    .as_ref()
                    .and_then(|listener| view_origin(&listener.core))
                    .as_deref()
                    == Some(selected_site)
            })
    }
}

impl App {
    pub(super) fn choose_page_appearance(&mut self, id: u64, hwnd: HWND, url: &str) {
        let Some(live) = self.live.get_mut(&id) else {
            return;
        };
        let Some(document) = live
            .view
            .document_stamp()
            .filter(|_| model::navigation::allowed(url))
        else {
            dialog::info(hwnd, TITLE, "Wait for the webpage to finish loading.");
            return;
        };
        let current = if let Some(existing) = &live.page_appearance {
            if existing.0.pending.get() || existing.0.reset.get() {
                return;
            }
            (existing.0.applied.get(), existing.0.site.borrow().is_some())
        } else {
            (Scheme::Profile, false)
        };
        let choices = [
            ("Use profile default", (Scheme::Profile, false)),
            ("Prefer light on this page", (Scheme::Light, false)),
            ("Prefer dark on this page", (Scheme::Dark, false)),
            (
                "Prefer light on this site in this tab",
                (Scheme::Light, true),
            ),
            ("Prefer dark on this site in this tab", (Scheme::Dark, true)),
            (
                "Automatically darken this page (experimental)",
                (Scheme::AutoDark, false),
            ),
            (
                "Automatically darken this site in this tab (experimental)",
                (Scheme::AutoDark, true),
            ),
        ];
        let labels = choices.map(|(label, choice)| {
            if choice == current {
                format!("{label} (current)")
            } else {
                label.to_owned()
            }
        });
        let Some(index) = dialog::pick(hwnd, TITLE, &labels) else {
            return;
        };
        let (scheme, keep_on_site) = choices[index].1;
        if (scheme, keep_on_site) == current {
            return;
        }
        if !document.is_current() {
            dialog::info(
                hwnd,
                TITLE,
                "The page changed while choosing its appearance.",
            );
            return;
        }
        let site = if keep_on_site {
            let Some(origin) = view_origin(&live.view.core) else {
                dialog::info(hwnd, TITLE, "Astra could not identify the current website.");
                return;
            };
            Some(Rc::from(origin))
        } else {
            None
        };
        let appearance = live
            .page_appearance
            .get_or_insert_with(|| Override::new(hwnd));
        appearance.0.hwnd.set(hwnd);
        if scheme == current.0 {
            *appearance.0.site.borrow_mut() = site;
            return;
        }
        if appearance.0.watch_navigation(&live.view.core).is_err() {
            dialog::info(
                hwnd,
                TITLE,
                "WebView2 could not prepare the page appearance control.",
            );
            return;
        }
        appearance.0.apply(Some(Selection {
            scheme,
            document,
            site,
        }));
    }

    pub(super) fn update_page_theme(&self, hwnd: HWND) {
        if self.sync_page_theme().is_err() {
            dialog::info(
                hwnd,
                "Website appearance",
                "WebView2 could not apply this appearance preference. Astra will retry when it opens another page view.",
            );
        }
    }

    pub(super) fn refresh_system_page_theme(&self) {
        if matches!(
            self.state.settings.page_theme,
            PageTheme::MatchBrowser | PageTheme::System
        ) {
            let _ = self.sync_page_theme();
        }
    }

    fn sync_page_theme(&self) -> windows::core::Result<()> {
        // All live controllers in this process share one WebView2 profile.
        if let Some(live) = self.live.values().next() {
            live.view
                .update_page_theme(prefers_dark(&self.state.settings))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::same_site;

    #[test]
    fn site_appearance_allows_the_same_origin_with_a_different_path() {
        assert!(same_site(
            "https://example.org",
            "https://EXAMPLE.ORG:443/watch?video=1"
        ));
    }

    #[test]
    fn site_appearance_rejects_different_ports_hosts_schemes_and_credentials() {
        for destination in [
            "https://example.org:8443/watch",
            "https://www.example.org/watch",
            "https://example.org.other.org/watch",
            "http://example.org/watch",
            "https://user@example.org/watch",
            "about:blank",
        ] {
            assert!(!same_site("https://example.org", destination));
        }
        assert!(!same_site("", "about:blank"));
    }
}
