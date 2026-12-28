//! MSAA identities for client controls and metadata for the native address edit.

use model::{shortcuts, Action, Settings};
use windows::{
    core::{w, GUID, PCWSTR},
    Win32::{
        Foundation::HWND,
        System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
        UI::Accessibility::{
            AcceleratorKey_Property_GUID, CLSID_AccPropServices, HelpText_Property_GUID,
            IAccPropServices, Name_Property_GUID, PROPID_ACC_HELP, PROPID_ACC_KEYBOARDSHORTCUT,
            PROPID_ACC_NAME,
        },
    },
};
use windows_sys::Win32::{
    Foundation::HWND as RawHwnd,
    UI::{
        Accessibility::NotifyWinEvent,
        WindowsAndMessaging::{CHILDID_SELF, EVENT_OBJECT_ACCELERATORCHANGE, OBJID_CLIENT},
    },
};

mod client;
pub(super) use client::{focus_changed, layout_changed, object, properties_changed};

const SHORTCUT_PROPERTIES: [GUID; 2] = [PROPID_ACC_KEYBOARDSHORTCUT, AcceleratorKey_Property_GUID];
const ADDRESS_PROPERTIES: [GUID; 6] = [
    PROPID_ACC_NAME,
    Name_Property_GUID,
    PROPID_ACC_HELP,
    HelpText_Property_GUID,
    SHORTCUT_PROPERTIES[0],
    SHORTCUT_PROPERTIES[1],
];

pub(super) struct AddressEdit {
    services: Option<IAccPropServices>,
    edit: HWND,
    shortcut: Option<String>,
}

impl AddressEdit {
    pub(super) unsafe fn new(edit: RawHwnd, settings: &Settings) -> Self {
        let services = CoCreateInstance(&CLSID_AccPropServices, None, CLSCTX_INPROC_SERVER).ok();
        let mut address = Self {
            services,
            edit: HWND(edit),
            shortcut: None,
        };
        for property in [PROPID_ACC_NAME, Name_Property_GUID] {
            address.set(property, w!("Address and search bar"));
        }
        for property in [PROPID_ACC_HELP, HelpText_Property_GUID] {
            address.set(
                property,
                w!(
                    "Type a web address or search terms. By default, Enter submits the text \
                    or opens the chosen suggestion, Up Arrow and Down Arrow choose a suggestion, \
                    and Escape closes the suggestion list."
                ),
            );
        }
        address.update_shortcut(settings, false);
        address
    }

    unsafe fn set(&self, property: GUID, text: PCWSTR) -> bool {
        self.services.as_ref().is_some_and(|services| {
            services
                .SetHwndPropStr(self.edit, OBJID_CLIENT as u32, CHILDID_SELF, property, text)
                .is_ok()
        })
    }

    pub(super) unsafe fn update_shortcut(&mut self, settings: &Settings, notify: bool) {
        let Some(services) = &self.services else {
            return;
        };
        let shortcut = shortcuts::display(Action::FocusAddress, settings);
        if self.shortcut == shortcut {
            return;
        }
        let changed = if let Some(chord) = &shortcut {
            let wide = super::wide(chord);
            let text = PCWSTR(wide.as_ptr());
            let msaa = self.set(SHORTCUT_PROPERTIES[0], text);
            let uia = self.set(SHORTCUT_PROPERTIES[1], text);
            msaa || uia
        } else {
            services
                .ClearHwndProps(
                    self.edit,
                    OBJID_CLIENT as u32,
                    CHILDID_SELF,
                    &SHORTCUT_PROPERTIES,
                )
                .is_ok()
        };
        if changed {
            self.shortcut = shortcut;
            if notify {
                NotifyWinEvent(
                    EVENT_OBJECT_ACCELERATORCHANGE,
                    self.edit.0,
                    OBJID_CLIENT,
                    CHILDID_SELF as i32,
                );
            }
        }
    }

    pub(super) unsafe fn clear(&mut self) {
        if let Some(services) = self.services.take() {
            let _ = services.ClearHwndProps(
                self.edit,
                OBJID_CLIENT as u32,
                CHILDID_SELF,
                &ADDRESS_PROPERTIES,
            );
        }
    }
}
