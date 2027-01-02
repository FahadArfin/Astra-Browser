use std::rc::Rc;

use model::{
    navigation,
    settings::{site_engine_host, SiteEngine},
};
use ui::dialog::{choose_with_icons, confirm};
use windows_sys::Win32::Foundation::HWND;

use super::popup::{self, AvailableActions, Page, SiteAction};

const TITLE: &str = "Rendering engine";
const CHOICES: &[(SiteEngine, &str)] = &[
    (SiteEngine::Auto, "Automatic"),
    (SiteEngine::WebView2, "WebView2"),
    (SiteEngine::Servo, "Prefer Servo · WebView2 fallback"),
    (
        SiteEngine::ForceServo,
        "Force Servo · Stop on startup failure",
    ),
];

#[derive(Clone)]
pub(crate) struct EnginePreference {
    pub current: SiteEngine,
    pub servo_allowed: bool,
    pub set: Rc<dyn Fn(SiteEngine)>,
}

impl EnginePreference {
    pub(super) fn choose(&self, hwnd: HWND, origin: &str) {
        let Some(host) = site_engine_host(origin) else {
            return;
        };
        let choices = if self.servo_allowed {
            CHOICES
        } else {
            &CHOICES[..2]
        };
        let labels: Vec<_> = choices.iter().map(|&(_, name)| name.to_owned()).collect();
        let selection = choices
            .iter()
            .position(|&(choice, _)| choice == self.current);
        let availability = if self.servo_allowed {
            "Servo is experimental. Use it for public pages only."
        } else {
            "Servo is unavailable for this address or profile."
        };
        let description = format!("Save an engine preference for {host}.\n{availability}");
        let Some((choice, _)) =
            choose_with_icons(hwnd, TITLE, &description, &labels, selection, &[])
                .and_then(|index| choices.get(index).copied())
        else {
            return;
        };
        let fallback = match choice {
            SiteEngine::Servo => Some("Astra opens this page in WebView2."),
            SiteEngine::ForceServo => Some("Astra stops loading this page."),
            _ => None,
        };
        if let Some(fallback) = fallback {
            let sharing = if host == "x.com" {
                "Eligible X tabs may share one Servo process and temporary site data. Links to other sites can be blocked.\n\n"
            } else {
                ""
            };
            let prompt = format!(
                "Save this preference for {host} and reopen the tab in experimental Servo?\n\n\
                 Use Servo for public pages only. Avoid private links, sign-ins, and passwords. \
                 Local processes can see the URL Astra sends to Servo. Astra cannot track the \
                 address or verify the connection inside Servo.\n\n\
                 {sharing}If Servo fails to start, {fallback}"
            );
            if !confirm(hwnd, TITLE, &prompt) {
                return;
            }
        }
        (self.set)(choice);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum UnobservedSite {
    Servo,
    ServoStarting,
    ServoFailed,
    WebView2Unavailable,
}

impl UnobservedSite {
    pub(super) fn status(self) -> &'static str {
        match self {
            Self::Servo => "Servo · Page and connection unverified",
            Self::ServoStarting => "Starting Servo…",
            Self::ServoFailed => "Servo · Page unavailable",
            Self::WebView2Unavailable => "Site connection unavailable",
        }
    }
}

pub(crate) fn show_without_webview(
    hwnd: HWND,
    url: &str,
    state: UnobservedSite,
    engine: Option<EnginePreference>,
) {
    let Some(anchor) = popup::anchor(hwnd) else {
        return;
    };
    let address = navigation::web_url(url);
    let origin = navigation::origin(url);
    let action = popup::show(
        hwnd,
        anchor,
        Page::Overview,
        &origin,
        address.as_ref(),
        AvailableActions {
            engine: engine.as_ref().map(|engine| engine.current),
            unobserved: Some(state),
            ..Default::default()
        },
    );
    if let (Some(SiteAction::Engine(_)), Some(engine)) = (action, engine) {
        engine.choose(hwnd, &origin);
    }
}
