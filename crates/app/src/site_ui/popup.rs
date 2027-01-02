//! Toolbar-anchored site information with native, individually named actions.

use model::{settings::SiteEngine, Action};
use ui::{
    dialog::{finish, Template},
    theme::Theme,
    vector,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX},
        UI::{
            Controls::{
                BST_HOT, CDDS_PREPAINT, CDIS_HOT, CDRF_SKIPDEFAULT, NMCUSTOMDRAW, NMHDR,
                NM_CUSTOMDRAW,
            },
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::GetFocus,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::*,
        },
    },
};

use super::{passkeys, UnobservedSite, CERTIFICATE_ERROR_TITLE};

const BUTTON: u16 = 0x0080;
const STATIC: u16 = 0x0082;
const ORIGIN: u16 = 101;
const STATUS: u16 = 102;
const ORIGIN_NOTICE: u16 = 103;
const FIRST_ACTION: u16 = 200;
const WIDTH: u16 = 192;
const INSET: u16 = 8;
const ROW_HEIGHT: u16 = 19;

#[derive(Clone, Copy)]
pub(super) enum Page {
    Overview,
    CookiesAndData,
    More,
}

#[derive(Clone, Copy)]
pub(super) enum SiteAction {
    Back,
    Connection,
    Permissions,
    Settings,
    CookiesAndData,
    Certificate,
    More,
    History,
    Cookies,
    Storage,
    Address,
    Passkeys,
    Credentials,
    SmartScreen,
    CertificateError,
    CompatibilityMode(bool),
    Engine(SiteEngine),
}

impl SiteAction {
    fn presentation(self) -> (&'static str, u16) {
        match self {
            Self::Back => ("Back", 0xe72b),
            Self::Connection => ("Connection details", 0xe946),
            Self::Permissions => ("Site permissions", 0xe713),
            Self::Settings => ("Site settings", 0xe713),
            Self::CookiesAndData => ("Cookies and site data", 0xe8b7),
            Self::Certificate => ("View server certificate", 0xe7c3),
            Self::More => ("More", 0xe712),
            Self::History => ("Site history", 0xe81c),
            Self::Cookies => ("Review cookies", 0xe8a5),
            Self::Storage => ("Site storage", 0xe8b7),
            Self::Address => ("Site address", 0xe71b),
            Self::Passkeys => (passkeys::TITLE, 0xe8d7),
            Self::Credentials => ("Passwords and credentials", 0xe72e),
            Self::SmartScreen => ("SmartScreen protection", 0xea18),
            Self::CertificateError => (CERTIFICATE_ERROR_TITLE, 0xe7ba),
            Self::CompatibilityMode(true) => ("Compatibility mode · On", 0xe713),
            Self::CompatibilityMode(false) => ("Compatibility mode · Off", 0xe713),
            Self::Engine(SiteEngine::Auto) => ("Rendering engine · Automatic", 0xe713),
            Self::Engine(SiteEngine::WebView2) => ("Rendering engine · WebView2", 0xe713),
            Self::Engine(SiteEngine::Servo) => ("Rendering engine · Prefer Servo", 0xe713),
            Self::Engine(SiteEngine::ForceServo) => ("Rendering engine · Force Servo", 0xe713),
        }
    }
}

#[derive(Default)]
pub(super) struct AvailableActions {
    pub certificate_error: bool,
    pub compatibility_mode: Option<bool>,
    pub settings: bool,
    pub history: bool,
    pub engine: Option<SiteEngine>,
    pub unobserved: Option<UnobservedSite>,
}

pub(super) fn anchor(owner: HWND) -> Option<RECT> {
    crate::frame::action_anchor(owner, Action::SiteInfo)
        .or_else(|| crate::frame::action_anchor(owner, Action::Menu))
}

pub(super) fn show(
    owner: HWND,
    anchor: RECT,
    page: Page,
    origin: &str,
    address: Option<&url::Url>,
    available: AvailableActions,
) -> Option<SiteAction> {
    use SiteAction::*;

    let observed = address.filter(|_| available.unobserved.is_none());
    let https = observed.is_some_and(|url| url.scheme() == "https");
    let status = match (observed.map(url::Url::scheme), available.unobserved) {
        (Some("https"), _) => "HTTPS address · Security details unverified",
        (Some("http"), _) => "HTTP · Connection is unencrypted",
        _ if available.certificate_error => "A certificate request was blocked in this tab.",
        (_, Some(state)) => state.status(),
        _ => "No HTTP or HTTPS site connection",
    };
    let page = if observed.is_some() {
        page
    } else {
        Page::Overview
    };
    let (title, mut actions) = match page {
        Page::Overview if observed.is_none() => ("Site information", Vec::new()),
        Page::Overview => {
            let mut actions = vec![Connection, Permissions];
            if available.settings {
                actions.push(Settings);
            }
            actions.push(CookiesAndData);
            if https {
                actions.push(Certificate);
            }
            if let Some(enabled) = available.compatibility_mode {
                actions.push(CompatibilityMode(enabled));
            }
            ("Site information", actions)
        }
        Page::CookiesAndData => ("Cookies and site data", vec![Back, Cookies, Storage]),
        Page::More => {
            let mut actions = vec![Back, Address, Passkeys, Credentials, SmartScreen];
            if available.history {
                actions.insert(1, History);
            }
            ("More site information", actions)
        }
    };
    if matches!(page, Page::Overview) {
        if let Some(choice) = available.engine {
            actions.push(Engine(choice));
        }
        if observed.is_some() {
            actions.push(More);
        }
    }
    if available.certificate_error && (observed.is_none() || matches!(page, Page::More)) {
        actions.push(CertificateError);
    }

    let encoded_host = address
        .and_then(url::Url::domain)
        .is_some_and(|domain| domain.split('.').any(|label| label.starts_with("xn--")));
    let status_top = if address.is_some() { 17 } else { 4 };
    let first_row = status_top + if encoded_host { 28 } else { 16 };
    let inner = WIDTH - 2 * INSET;
    let height = first_row + ROW_HEIGHT * actions.len() as u16 + 5;
    let mut template = Template::new(title, WIDTH, height);
    let static_style = SS_NOPREFIX | SS_CENTERIMAGE | SS_ENDELLIPSIS;
    if address.is_some() {
        let label = if available.unobserved.is_some() {
            format!("Requested origin · {origin}")
        } else {
            origin.to_owned()
        };
        // Keep the full validated ASCII origin in the native label for accessibility.
        template.add(
            STATIC,
            ORIGIN,
            static_style,
            0,
            [INSET, 4, inner, 13],
            &label,
        );
    }
    template.add(
        STATIC,
        STATUS,
        static_style,
        0,
        [INSET, status_top, inner, 12],
        status,
    );
    if encoded_host {
        template.add(
            STATIC,
            ORIGIN_NOTICE,
            static_style,
            0,
            [INSET, status_top + 12, inner, 12],
            "Check the spelling of this encoded domain.",
        );
    }
    for (index, action) in actions.iter().enumerate() {
        let index = index as u16;
        template.add(
            BUTTON,
            FIRST_ACTION + index,
            WS_TABSTOP | (BS_PUSHBUTTON | BS_LEFT) as u32,
            0,
            [INSET, first_row + ROW_HEIGHT * index, inner, ROW_HEIGHT],
            action.presentation().0,
        );
    }

    let actions = actions.as_slice();
    // The flyout destroys its controls before returning, including on dismissal.
    let result = unsafe {
        template.show_flyout(
            owner,
            anchor,
            Some(dialog_proc),
            (&raw const actions) as LPARAM,
        )
    };
    let index = usize::try_from(result).ok()?.checked_sub(1)?;
    actions.get(index).copied()
}

unsafe extern "system" fn dialog_proc(dialog: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match message {
        WM_INITDIALOG => {
            ui::controls::install(dialog);
            ui::controls::set_muted(GetDlgItem(dialog, i32::from(STATUS)));
            ui::controls::set_muted(GetDlgItem(dialog, i32::from(ORIGIN_NOTICE)));
            // See native Button custom draw before the shared dialog styling does.
            SetWindowSubclass(dialog, Some(row_style), 0, lp as usize);
            1
        }
        WM_COMMAND if wp >> 16 == BN_CLICKED as usize && (wp as u16) >= FIRST_ACTION && lp != 0 => {
            finish(dialog, (wp as u16 - FIRST_ACTION) as isize + 1);
            1
        }
        WM_CLOSE => {
            finish(dialog, 0);
            1
        }
        _ => 0,
    }
}

unsafe extern "system" fn row_style(
    dialog: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    reference: usize,
) -> LRESULT {
    if message == WM_NCDESTROY {
        RemoveWindowSubclass(dialog, Some(row_style), id);
    } else if message == WM_NOTIFY && lp != 0 {
        let notice = &*(lp as *const NMHDR);
        let actions = *(reference as *const &[SiteAction]);
        if let Some(action) = notice
            .idFrom
            .checked_sub(usize::from(FIRST_ACTION))
            .and_then(|index| actions.get(index))
            .filter(|_| notice.code == NM_CUSTOMDRAW)
        {
            let draw = &*(lp as *const NMCUSTOMDRAW);
            let theme = Theme::for_window(dialog);
            if draw.dwDrawStage == CDDS_PREPAINT
                && !theme.high
                && !draw.hdc.is_null()
                && draw_row(draw, *action, theme)
            {
                return CDRF_SKIPDEFAULT as LRESULT;
            }
        }
    }
    DefSubclassProc(dialog, message, wp, lp)
}

unsafe fn draw_row(draw: &NMCUSTOMDRAW, action: SiteAction, theme: Theme) -> bool {
    let dc = draw.hdc;
    let saved = SaveDC(dc);
    if saved == 0 {
        return false;
    }
    let button = draw.hdr.hwndFrom;
    let dpi = GetDpiForWindow(button).max(96);
    let px = |dip: i32| (dip * dpi as i32 + 48) / 96;
    let mut row = draw.rc;
    let brush = GetStockObject(DC_BRUSH);
    SetDCBrushColor(dc, theme.surface);
    FillRect(dc, &row, brush);
    row.top += px(1);
    row.bottom -= px(1);

    let state = SendMessageW(button, BM_GETSTATE, 0, 0) as u32;
    let hot = state & BST_HOT != 0 || draw.uItemState & CDIS_HOT != 0;
    let pressed = state & BST_PUSHED != 0;
    let (background, text, icon) = if pressed {
        (theme.selected, theme.selected_text, theme.selected_text)
    } else if hot {
        (theme.hover, theme.hover_text, theme.hover_text)
    } else {
        (theme.surface, theme.text, theme.muted)
    };
    let diameter = px(8);
    if (hot || pressed) && !vector::rounded(dc, row, diameter as f32 / 2.0, background, None) {
        SelectObject(dc, brush);
        SelectObject(dc, GetStockObject(NULL_PEN));
        SetDCBrushColor(dc, background);
        RoundRect(
            dc, row.left, row.top, row.right, row.bottom, diameter, diameter,
        );
    }

    let (label, glyph) = action.presentation();
    let mut label_bounds = row;
    label_bounds.left += px(34);
    label_bounds.right -= px(24);
    let flags = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
    let font = SendMessageW(button, WM_GETFONT, 0, 0) as HFONT;
    if !font.is_null() {
        SelectObject(dc, font);
    }
    SetBkMode(dc, TRANSPARENT as i32);
    SetBkColor(dc, background);
    SetTextColor(dc, text);
    let label: Vec<_> = label.encode_utf16().collect();
    DrawTextW(
        dc,
        label.as_ptr(),
        label.len() as i32,
        &mut label_bounds,
        flags | DT_END_ELLIPSIS,
    );

    let icon_font = CreateFontW(
        -px(15),
        0,
        0,
        0,
        FW_NORMAL as i32,
        0,
        0,
        0,
        u32::from(DEFAULT_CHARSET),
        0,
        0,
        0,
        0,
        w!("Segoe MDL2 Assets"),
    );
    if !icon_font.is_null() {
        let previous = SelectObject(dc, icon_font);
        let mut leading = RECT {
            left: row.left + px(9),
            right: row.left + px(26),
            ..row
        };
        draw_glyph(dc, glyph, &mut leading, icon);
        if !matches!(action, SiteAction::Back) {
            let mut trailing = RECT {
                left: row.right - px(23),
                right: row.right - px(6),
                ..row
            };
            draw_glyph(dc, 0xe76c, &mut trailing, icon);
        }
        SelectObject(dc, previous);
        DeleteObject(icon_font);
    }

    if GetFocus() == button
        && SendMessageW(button, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0
    {
        SetTextColor(dc, text);
        DrawFocusRect(dc, &row);
    }
    RestoreDC(dc, saved);
    true
}

unsafe fn draw_glyph(dc: HDC, glyph: u16, bounds: &mut RECT, color: COLORREF) {
    SetTextColor(dc, color);
    DrawTextW(
        dc,
        &glyph,
        1,
        bounds,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
}
