//! A dedicated controller for one reviewed document in a regular profile.

use super::{Item, PageKind, Pages};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, BasicAuthenticationRequestedEventHandler,
    ClientCertificateRequestedEventHandler, ContextMenuRequestedEventHandler,
    CreateCoreWebView2ControllerCompletedHandler, DownloadStartingEventHandler, EventClosure,
    LaunchingExternalUriSchemeEventHandler, Microsoft::Web::WebView2::Win32::*,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler, ProcessFailedEventHandler,
    ScreenCaptureStartingEventHandler, ScriptDialogOpeningEventHandler,
    ServerCertificateErrorDetectedEventHandler, SourceChangedEventHandler,
};
use windows::{
    core::{Interface, Result as WinResult, BOOL, HSTRING},
    Win32::{
        Foundation::{E_ACCESSDENIED, E_POINTER, HWND, LPARAM, LRESULT, RECT, WPARAM},
        UI::{
            Input::KeyboardAndMouse::VK_ESCAPE,
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
            WindowsAndMessaging::WM_NCDESTROY,
        },
    },
};

type Complete = Box<dyn FnOnce(Result<Panel, String>)>;

/// The panel owns its dedicated controller. All calls belong to its UI apartment.
pub struct Panel {
    state: Rc<Session>,
}

impl Panel {
    pub fn resize(&self, width: i32, height: i32) -> WinResult<()> {
        let controller = self.state.controller().ok_or(E_ACCESSDENIED)?;
        // SAFETY: The controller and its owner are bound to this UI apartment.
        unsafe {
            if width <= 0 || height <= 0 {
                return controller.SetIsVisible(false);
            }
            controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            })?;
            controller.SetIsVisible(true)
        }
    }

    pub fn focus(&self) {
        if let Some(controller) = self.state.controller() {
            let _ = unsafe { controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
        }
    }

    pub fn owner_moved(&self) {
        if let Some(controller) = self.state.controller() {
            let _ = unsafe { controller.NotifyParentWindowPositionChanged() };
        }
    }

    /// Run a fixed native diagnostic on the committed reviewed document.
    /// The caller supplies its own script from native code.
    #[doc(hidden)]
    pub fn execute_diagnostic_script(
        &self,
        script: &HSTRING,
        handler: &ICoreWebView2ExecuteScriptCompletedHandler,
    ) -> WinResult<()> {
        let controller = self.state.controller().ok_or(E_ACCESSDENIED)?;
        // SAFETY: The controller and callback belong to the panel's UI apartment.
        let (core, source) = unsafe {
            let core = controller.CoreWebView2()?;
            let source = crate::read_page_text(|out| core.Source(out), String::from_utf16_lossy)?;
            (core, source)
        };
        if !self.state.address.matches(&source) {
            return Err(E_ACCESSDENIED.into());
        }
        unsafe { core.ExecuteScript(script, handler) }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.state.retire();
    }
}

struct Session {
    owner: Cell<HWND>,
    controller: RefCell<Option<ICoreWebView2Controller>>,
    complete: Cell<Option<Complete>>,
    close: Box<dyn Fn()>,
    id: String,
    address: PanelAddress,
    navigation: Cell<Option<u64>>,
}

struct PanelAddress {
    entry: String,
    saw_entry: Cell<bool>,
}

impl PanelAddress {
    fn new(entry: String) -> Self {
        Self {
            entry,
            saw_entry: Cell::new(false),
        }
    }

    fn observe(&self, source: &str, new_document: bool) -> bool {
        if new_document {
            // The first committed source must be the exact reviewed address.
            // A fragment on a second document is never a same-document route.
            return source == self.entry && !self.saw_entry.replace(true);
        }
        self.matches(source)
    }

    fn matches(&self, source: &str) -> bool {
        source == self.entry
            || (self.saw_entry.get() && document_part(source) == document_part(&self.entry))
    }
}

fn document_part(address: &str) -> &str {
    address
        .split_once('#')
        .map_or(address, |(document, _)| document)
}

impl Session {
    fn bind(
        owner: HWND,
        id: String,
        address: PanelAddress,
        close: Box<dyn Fn()>,
        complete: Complete,
    ) -> Option<Rc<Self>> {
        let session = Rc::new(Self {
            owner: Cell::new(owner),
            controller: RefCell::new(None),
            complete: Cell::new(Some(complete)),
            close,
            id,
            address,
            navigation: Cell::new(None),
        });
        // The subclass owns a strong reference until explicit retirement or
        // WM_NCDESTROY. COM callbacks hold weak references. An HWND value can
        // be recycled before an asynchronous controller callback returns.
        let reference = Rc::into_raw(session.clone());
        if unsafe { SetWindowSubclass(owner, Some(owner_proc), reference as usize, 0) }.as_bool() {
            Some(session)
        } else {
            drop(unsafe { Rc::from_raw(reference) });
            session.owner.set(HWND::default());
            session.fail("Could not attach the extension panel to its window.".into());
            None
        }
    }

    fn active(&self) -> bool {
        self.owner.get() != HWND::default()
    }

    fn controller(&self) -> Option<ICoreWebView2Controller> {
        self.controller.borrow().clone()
    }

    fn retire(self: &Rc<Self>) {
        let owner = self.owner.replace(HWND::default());
        if owner != HWND::default() {
            // SAFETY: This is the identifier and reference installed by bind.
            let reference = Rc::as_ptr(self);
            if unsafe { RemoveWindowSubclass(owner, Some(owner_proc), reference as usize) }
                .as_bool()
            {
                drop(unsafe { Rc::from_raw(reference) });
            }
        }
        let controller = self.controller.borrow_mut().take();
        if let Some(controller) = controller {
            let _ = unsafe { controller.Close() };
        }
    }

    fn fail(self: &Rc<Self>, error: String) {
        let was_active = self.active();
        let complete = self.complete.take();
        self.retire();
        if let Some(complete) = complete {
            complete(Err(error));
        } else if was_active {
            // A ready panel has no startup callback left. Close its native window.
            (self.close)();
        }
    }

    fn ready(self: &Rc<Self>) {
        if let Some(complete) = self.complete.take() {
            complete(Ok(Panel {
                state: self.clone(),
            }));
        }
    }
}

unsafe extern "system" fn owner_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_NCDESTROY
        && unsafe { RemoveWindowSubclass(hwnd, Some(owner_proc), id) }.as_bool()
    {
        // SAFETY: Removal transfers back the strong reference installed by bind.
        let session = unsafe { Rc::from_raw(id as *const Session) };
        session.owner.set(HWND::default());
        session.fail("The extension panel window was closed.".into());
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[derive(PartialEq, Eq)]
struct ProfileIdentity {
    name: String,
    path: String,
}

fn profile_identity(core: &ICoreWebView2) -> WinResult<ProfileIdentity> {
    // SAFETY: Profile metadata is read on the controller's UI apartment.
    unsafe {
        let profile = core.cast::<ICoreWebView2_13>()?.Profile()?;
        let mut private = BOOL::default();
        profile.IsInPrivateModeEnabled(&mut private)?;
        if private.as_bool() {
            return Err(windows::core::Error::new(
                E_ACCESSDENIED,
                "Extension pages require a regular profile",
            ));
        }
        Ok(ProfileIdentity {
            name: crate::read_page_text(|out| profile.ProfileName(out), String::from_utf16_lossy)?,
            path: crate::read_page_text(|out| profile.ProfilePath(out), String::from_utf16_lossy)?,
        })
    }
}

/// Open one declared package page in its own hidden controller. The callback
/// receives a panel after its exact initial document commits successfully.
/// The native `close` callback handles the controller's Escape accelerator.
pub fn open_panel(
    core: &ICoreWebView2,
    hwnd: isize,
    item: &Item,
    pages: &Pages,
    kind: PageKind,
    close: impl Fn() + 'static,
    complete: impl FnOnce(Result<Panel, String>) + 'static,
) {
    if item.is_runtime_component() || !item.enabled {
        return complete(Err("This extension has no available panel.".into()));
    }
    let Some(url) = pages.extension_url(&item.id, kind) else {
        return complete(Err(
            "This extension has no reviewed page for this panel.".into()
        ));
    };
    let Some(session) = Session::bind(
        HWND(hwnd as *mut _),
        item.id.clone(),
        PanelAddress::new(url),
        Box::new(close),
        Box::new(complete),
    ) else {
        return;
    };
    let settings = (|| {
        let profile = profile_identity(core)?;
        if profile.name.is_empty() || profile.path.is_empty() {
            return Err(E_ACCESSDENIED.into());
        }
        // SAFETY: Use the originating controller's own environment and profile.
        let environment = unsafe { core.cast::<ICoreWebView2_2>()?.Environment()? }
            .cast::<ICoreWebView2Environment10>()?;
        Ok::<_, windows::core::Error>((profile, environment))
    })();
    let (profile, environment) = match settings {
        Ok(settings) => settings,
        Err(error) => return session.fail(format!("Open the extension panel profile: {error}")),
    };
    if !session.active() {
        return;
    }
    let request = Rc::downgrade(&session);
    super::list(core, move |items| {
        let Some(session) = request.upgrade().filter(|session| session.active()) else {
            return;
        };
        match installed_item(items, &session.id) {
            Ok(item) => create_controller(&session, environment, profile, item.extension),
            Err(error) => session.fail(error),
        }
    });
}

fn installed_item(items: Result<Vec<Item>, String>, id: &str) -> Result<Item, String> {
    items?
        .into_iter()
        .find(|item| item.id == id && item.enabled && !item.is_runtime_component())
        .ok_or_else(|| "The extension was disabled or removed.".into())
}

fn create_controller(
    session: &Rc<Session>,
    environment: ICoreWebView2Environment10,
    profile: ProfileIdentity,
    extension: ICoreWebView2BrowserExtension,
) {
    let name = HSTRING::from(&profile.name);
    let request = Rc::downgrade(session);
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
        move |status, controller| {
            let Some(session) = request.upgrade().filter(|session| session.active()) else {
                if let Some(controller) = controller {
                    let _ = unsafe { controller.Close() };
                }
                return Ok(());
            };
            *session.controller.borrow_mut() = controller.clone();
            let setup = status.and_then(|()| {
                configure(&session, &controller.ok_or(E_POINTER)?, &profile, extension)
            });
            if let Err(error) = setup {
                session.fail(format!("Set up the extension panel: {error}"));
            }
            Ok(())
        },
    ));
    let started = (|| unsafe {
        let options = environment.CreateCoreWebView2ControllerOptions()?;
        options.SetProfileName(&name)?;
        options.SetIsInPrivateModeEnabled(false)?;
        if session.active() {
            environment.CreateCoreWebView2ControllerWithOptions(
                session.owner.get(),
                &options,
                &handler,
            )?;
        }
        Ok::<_, windows::core::Error>(())
    })();
    if let Err(error) = started {
        session.fail(format!("Create the extension panel: {error}"));
    }
}

fn configure(
    session: &Rc<Session>,
    controller: &ICoreWebView2Controller,
    identity: &ProfileIdentity,
    extension: ICoreWebView2BrowserExtension,
) -> WinResult<()> {
    // SAFETY: The hidden controller is on the current UI apartment. All
    // settings below govern this controller. Profile preferences are inherited.
    unsafe {
        controller.SetIsVisible(false)?;
        let core = controller.CoreWebView2()?;
        if profile_identity(&core)? != *identity || !extension_enabled(&extension)? {
            return Err(E_ACCESSDENIED.into());
        }
        crate::launch_policy::check_broker(&core)?;
        if !crate::reputation_checks_required(&core)? {
            return Err(E_ACCESSDENIED.into());
        }

        let settings = core.Settings()?.cast::<ICoreWebView2Settings6>()?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreDefaultScriptDialogsEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsBuiltInErrorPageEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        settings.SetIsZoomControlEnabled(false)?;
        settings.SetAreBrowserAcceleratorKeysEnabled(false)?;
        settings.SetIsPinchZoomEnabled(false)?;
        settings.SetIsSwipeNavigationEnabled(false)?;
        controller
            .cast::<ICoreWebView2Controller4>()?
            .SetAllowExternalDrop(false)?;
        let (mut host_objects, mut messages) = (BOOL::from(true), BOOL::from(true));
        settings.AreHostObjectsAllowed(&mut host_objects)?;
        settings.IsWebMessageEnabled(&mut messages)?;
        if host_objects.as_bool() || messages.as_bool() {
            return Err(E_ACCESSDENIED.into());
        }

        install_navigation(session, &core, extension)?;
        install_restrictions(session, &core, controller)?;
        if session.active() {
            core.Navigate(&HSTRING::from(&session.address.entry))?;
        }
    }
    Ok(())
}

fn extension_enabled(extension: &ICoreWebView2BrowserExtension) -> WinResult<bool> {
    let mut enabled = BOOL::default();
    unsafe { extension.IsEnabled(&mut enabled)? };
    Ok(enabled.as_bool())
}

fn install_navigation(
    session: &Rc<Session>,
    core: &ICoreWebView2,
    extension: ICoreWebView2BrowserExtension,
) -> WinResult<()> {
    let start = Rc::downgrade(session);
    let finish = Rc::downgrade(session);
    let source = Rc::downgrade(session);
    let failure = Rc::downgrade(session);
    let start_extension = extension.clone();
    let mut token = 0;
    unsafe {
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let args = args.ok_or(E_POINTER)?;
                let preferred =
                    start
                        .upgrade()
                        .filter(|session| session.active())
                        .filter(|session| {
                            session.navigation.get().is_none()
                                && crate::read_page_text(
                                    |out| args.Uri(out),
                                    String::from_utf16_lossy,
                                )
                                .is_ok_and(|uri| uri == session.address.entry)
                        });
                if let Some(session) = preferred {
                    let mut redirect = BOOL::default();
                    let mut id = 0;
                    if args.IsRedirected(&mut redirect).is_ok()
                        && !redirect.as_bool()
                        && args.NavigationId(&mut id).is_ok()
                        && extension_enabled(&start_extension).unwrap_or(false)
                        && session.active()
                        && session.navigation.get().is_none()
                    {
                        session.navigation.set(Some(id));
                        return Ok(());
                    }
                }
                args.SetCancel(true).inspect_err(|_| {
                    if let Some(session) = start.upgrade() {
                        session.fail(
                            "WebView2 could not cancel an extension panel navigation.".into(),
                        );
                    }
                })
            })),
            &mut token,
        )?;
        core.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |sender, args| {
                if let Some(session) = source
                    .upgrade()
                    .filter(|session| session.navigation.get().is_some())
                {
                    let current = (|| {
                        let mut new_document = BOOL::default();
                        args.ok_or(E_POINTER)?.IsNewDocument(&mut new_document)?;
                        let current = crate::read_page_text(
                            |out| sender.ok_or(E_POINTER)?.Source(out),
                            String::from_utf16_lossy,
                        )?;
                        Ok::<_, windows::core::Error>(
                            session.address.observe(&current, new_document.as_bool()),
                        )
                    })();
                    if !current.unwrap_or(false) {
                        session.fail("WebView2 changed the extension panel address.".into());
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                let Some(session) = finish.upgrade().filter(|session| session.active()) else {
                    return Ok(());
                };
                let result = (|| {
                    let args = args.ok_or(E_POINTER)?;
                    let mut id = 0;
                    args.NavigationId(&mut id)?;
                    if session
                        .navigation
                        .get()
                        .is_some_and(|expected| expected != id)
                    {
                        return Ok(None);
                    }
                    let mut success = BOOL::default();
                    let mut http_status = 0;
                    args.IsSuccess(&mut success)?;
                    args.cast::<ICoreWebView2NavigationCompletedEventArgs2>()?
                        .HttpStatusCode(&mut http_status)?;
                    let core = sender.as_ref().ok_or(E_POINTER)?;
                    let source =
                        crate::read_page_text(|out| core.Source(out), String::from_utf16_lossy)?;
                    if !success.as_bool()
                        || http_status >= 400
                        || !session.address.matches(&source)
                        || !extension_enabled(&extension)?
                        || session.navigation.get() != Some(id)
                    {
                        return Err(E_ACCESSDENIED.into());
                    }
                    Ok::<_, windows::core::Error>(Some(core))
                })();
                match result {
                    Ok(Some(core)) if session.active() => {
                        // IsEnabled can still report the prior state of a
                        // removed extension. Recheck profile membership after
                        // the asynchronous load before giving the shell a panel.
                        let verify = Rc::downgrade(&session);
                        super::list(core, move |items| {
                            if let Some(session) =
                                verify.upgrade().filter(|session| session.active())
                            {
                                match installed_item(items, &session.id) {
                                    Ok(_) => session.ready(),
                                    Err(error) => session.fail(error),
                                }
                            }
                        });
                    }
                    Err(error) => {
                        session.fail(format!("Load the reviewed extension page: {error}"))
                    }
                    _ => {}
                }
                Ok(())
            })),
            &mut token,
        )?;
        core.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                let read = args.ok_or(E_POINTER)?.ProcessFailedKind(&mut kind);
                if read.is_err()
                    || matches!(
                        kind,
                        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                            | COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                    )
                {
                    if let Some(session) = failure.upgrade() {
                        session.fail("The WebView2 extension panel stopped.".into());
                    }
                }
                read
            })),
            &mut token,
        )
    }
}

fn deny<T: Interface + 'static>(
    session: &Rc<Session>,
    reject: impl Fn(T) -> WinResult<()> + 'static,
) -> EventClosure<Option<ICoreWebView2>, Option<T>> {
    let session = Rc::downgrade(session);
    Box::new(move |_, args| {
        args.ok_or(E_POINTER.into())
            .and_then(&reject)
            .inspect_err(|_| {
                if let Some(session) = session.upgrade() {
                    session.fail("WebView2 could not apply the extension panel policy.".into());
                }
            })
    })
}

fn install_restrictions(
    session: &Rc<Session>,
    core: &ICoreWebView2,
    controller: &ICoreWebView2Controller,
) -> WinResult<()> {
    let keyboard = Rc::downgrade(session);
    let mut token = 0;
    // SAFETY: Register these handlers before navigation on the controller's STA.
    unsafe {
        let core = core.cast::<ICoreWebView2_27>()?;
        core.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(deny(
                session,
                |args: ICoreWebView2NavigationStartingEventArgs| args.SetCancel(true),
            )),
            &mut token,
        )?;
        core.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(deny(
                session,
                |args: ICoreWebView2PermissionRequestedEventArgs| {
                    let args = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>()?;
                    args.SetSavesInProfile(false)?;
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)
                },
            )),
            &mut token,
        )?;
        core.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(deny(
                session,
                |args: ICoreWebView2LaunchingExternalUriSchemeEventArgs| args.SetCancel(true),
            )),
            &mut token,
        )?;
        core.add_DownloadStarting(
            &DownloadStartingEventHandler::create(deny(
                session,
                |args: ICoreWebView2DownloadStartingEventArgs| {
                    args.SetCancel(true)?;
                    args.SetHandled(true)
                },
            )),
            &mut token,
        )?;
        core.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(deny(
                session,
                |args: ICoreWebView2NewWindowRequestedEventArgs| args.SetHandled(true),
            )),
            &mut token,
        )?;
        core.add_ScriptDialogOpening(
            // The default dialogs are disabled. Leaving the event unaccepted
            // completes it without showing UI or approving the request.
            &ScriptDialogOpeningEventHandler::create(Box::new(|_, _| Ok(()))),
            &mut token,
        )?;
        core.add_ScreenCaptureStarting(
            &ScreenCaptureStartingEventHandler::create(deny(
                session,
                |args: ICoreWebView2ScreenCaptureStartingEventArgs| args.SetCancel(true),
            )),
            &mut token,
        )?;
        core.add_ContextMenuRequested(
            &ContextMenuRequestedEventHandler::create(deny(
                session,
                |args: ICoreWebView2ContextMenuRequestedEventArgs| args.SetHandled(true),
            )),
            &mut token,
        )?;
        core.add_ServerCertificateErrorDetected(
            &ServerCertificateErrorDetectedEventHandler::create(deny(
                session,
                |args: ICoreWebView2ServerCertificateErrorDetectedEventArgs| {
                    args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)
                },
            )),
            &mut token,
        )?;
        core.add_ClientCertificateRequested(
            &ClientCertificateRequestedEventHandler::create(deny(
                session,
                |args: ICoreWebView2ClientCertificateRequestedEventArgs| {
                    args.SetCancel(true)?;
                    args.SetHandled(true)
                },
            )),
            &mut token,
        )?;
        core.add_BasicAuthenticationRequested(
            &BasicAuthenticationRequestedEventHandler::create(deny(
                session,
                |args: ICoreWebView2BasicAuthenticationRequestedEventArgs| args.SetCancel(true),
            )),
            &mut token,
        )?;
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let args = args.ok_or(E_POINTER)?;
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                let mut key = 0;
                args.KeyEventKind(&mut kind)?;
                args.VirtualKey(&mut key)?;
                if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && key == u32::from(VK_ESCAPE.0) {
                    args.SetHandled(true)?;
                    if let Some(session) = keyboard.upgrade().filter(|session| session.active()) {
                        (session.close)();
                    }
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

#[cfg(test)]
mod address_tests {
    use super::PanelAddress;

    const ENTRY: &str = "chrome-extension://abcdefghijklmnopabcdefghijklmnop/popup/index.html";

    #[test]
    fn verified_document_can_follow_internal_routes() {
        let address = PanelAddress::new(ENTRY.into());
        let login = format!("{ENTRY}#/login");
        assert!(!address.observe(&login, false));
        assert!(!address.observe(&login, true));
        assert!(address.observe(ENTRY, true));
        assert!(address.observe(&login, false));
        assert!(address.matches(&login));
        assert!(address.observe(ENTRY, false));
        assert!(!address.observe(ENTRY, true));
        assert!(!address.observe(&login, true));
    }

    #[test]
    fn verifies_the_entire_address_before_the_fragment() {
        let entry = format!("{ENTRY}#/reviewed?in=popup");
        let address = PanelAddress::new(entry.clone());
        assert!(address.observe(&entry, true));
        assert!(address.observe(&format!("{ENTRY}#/menu"), false));
        for source in [
            format!("{ENTRY}?extra=1#/menu"),
            format!("{ENTRY}.other#/menu"),
            ENTRY.replace("/popup/", "/options/"),
            ENTRY.replace("abcdefghijklmnop", "pppppppppppppppp"),
            "https://example.invalid/popup/index.html#/menu".into(),
        ] {
            assert!(!address.observe(&source, false), "{source}");
        }
    }
}
