use std::cell::{Cell, RefCell};
use std::rc::Rc;

use engine::DocumentStamp;
use model::PageTheme;
use ui::dialog;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use webview2_com::{CallDevToolsProtocolMethodCompletedHandler, NavigationStartingEventHandler};
use windows::core::BOOL;
use windows::core::{w, PCWSTR};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;

use crate::{queue, App, Msg};

pub(super) const OPTIONS: &[(&str, PageTheme)] = &[
    ("Match browser theme", PageTheme::MatchBrowser),
    ("Follow system", PageTheme::System),
    ("Light", PageTheme::Light),
    ("Dark", PageTheme::Dark),
];

const TITLE: &str = "Website appearance for this page";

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
    applied: Cell<Scheme>,
    pending: Cell<bool>,
    reset: Cell<bool>,
    hwnd: Cell<HWND>,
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
                    state.apply(Scheme::Profile, None);
                }
            }
        })));
    }

    fn apply(self: &Rc<Self>, choice: Scheme, document: Option<DocumentStamp>) {
        let Some(core) = self
            .listener
            .borrow()
            .as_ref()
            .map(|listener| listener.core.clone())
        else {
            return;
        };
        let current = self.applied.get();
        // Clear the existing override before switching between independent
        // CDP controls. Each completed step leaves a known appearance.
        let scheme = match (current, choice) {
            (Scheme::AutoDark, Scheme::Light | Scheme::Dark)
            | (Scheme::Light | Scheme::Dark, Scheme::AutoDark) => Scheme::Profile,
            _ => choice,
        };
        let (method, parameters) = scheme.command(current);
        self.pending.set(true);
        let weak = Rc::downgrade(self);
        let stamp = document.clone();
        let completed =
            CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, body| {
                if let Some(state) = weak.upgrade() {
                    let success = status.is_ok()
                        && serde_json::from_str::<serde_json::Value>(&body).is_ok_and(|value| {
                            value
                                .as_object()
                                .is_some_and(|result| !result.contains_key("error"))
                        });
                    state.finish(scheme, choice, success, stamp);
                }
                Ok(())
            }));
        // WebView2 CDP calls can complete out of order. Start a reset only
        // after the user's in-flight selection completes.
        if unsafe { core.CallDevToolsProtocolMethod(method, parameters, &completed) }.is_err() {
            self.finish(scheme, choice, false, document);
        }
    }

    fn finish(
        self: &Rc<Self>,
        scheme: Scheme,
        choice: Scheme,
        success: bool,
        document: Option<DocumentStamp>,
    ) {
        self.pending.set(false);
        if success {
            self.applied.set(scheme);
            if scheme != choice
                && !self.reset.get()
                && document.as_ref().is_some_and(DocumentStamp::is_current)
            {
                self.apply(choice, document);
                return;
            }
        } else {
            let weak = Rc::downgrade(self);
            queue(Msg::Exec(Box::new(move || {
                if let Some(state) = weak.upgrade() {
                    let hwnd = state.hwnd.get();
                    if document.as_ref().is_none_or(DocumentStamp::is_current)
                        && unsafe { IsWindow(hwnd) } != 0
                    {
                        let text = if scheme == Scheme::AutoDark {
                            "WebView2 could not enable automatic darkening. The profile appearance is active."
                        } else if document.is_some() {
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
            existing.0.applied.get()
        } else {
            Scheme::Profile
        };
        let choices = [
            ("Use profile default", Scheme::Profile),
            ("Prefer light on this page", Scheme::Light),
            ("Prefer dark on this page", Scheme::Dark),
            (
                "Automatically darken this page (experimental)",
                Scheme::AutoDark,
            ),
        ];
        let labels = choices.map(|(label, scheme)| {
            if scheme == current {
                format!("{label} (current)")
            } else {
                label.to_owned()
            }
        });
        let Some(index) = dialog::pick(hwnd, TITLE, &labels) else {
            return;
        };
        let choice = choices[index].1;
        if choice == current {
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
        let appearance = live
            .page_appearance
            .get_or_insert_with(|| Override::new(hwnd));
        if appearance.0.watch_navigation(&live.view.core).is_err() {
            dialog::info(
                hwnd,
                TITLE,
                "WebView2 could not prepare the page appearance control.",
            );
            return;
        }
        appearance.0.hwnd.set(hwnd);
        appearance.0.apply(choice, Some(document));
    }

    pub(super) fn update_page_theme(&self, hwnd: HWND) {
        let settings = &self.state.settings;
        if let Some(environment) = &self.env {
            environment.refresh_preferences(self.profile.private, settings);
        }
        // All live controllers in this process share one WebView2 profile.
        if let Some(live) = self.live.values().next() {
            if live.view.update_page_theme(settings).is_err() {
                dialog::info(
                    hwnd,
                    "Website appearance",
                    "WebView2 could not apply this appearance preference. Astra will retry when it opens another page view.",
                );
            }
        }
    }
}
