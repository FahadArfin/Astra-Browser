//! Media operations for a dedicated Astra player WebView. Ordinary tabs never
//! register here. The shell and its one direct child must agree on the embed.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};
use webview2_com::{
    take_pwstr, FrameContentLoadingEventHandler, FrameCreatedEventHandler,
    FrameDestroyedEventHandler, FrameNavigationStartingEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2ExecuteScriptCompletedHandler, ICoreWebView2Frame2,
        ICoreWebView2_4,
    },
    NavigationStartingEventHandler,
};
use windows::{
    core::{IUnknown, Interface, Result, BOOL, HSTRING, PWSTR},
    Win32::Foundation::E_ACCESSDENIED,
};

// The WebView's FrameCreated handler owns the route until controller close.
// No handler retains the WebView. Frame callbacks only borrow weak handles.
thread_local! {
    static ROUTES: RefCell<BTreeMap<usize, Weak<Route>>> = const { RefCell::new(BTreeMap::new()) };
}

struct Route {
    key: usize,
    claimed: Cell<bool>,
    child: RefCell<Option<Rc<Child>>>,
}

impl Drop for Route {
    fn drop(&mut self) {
        let _ = ROUTES.try_with(|routes| {
            let mut routes = routes.borrow_mut();
            if routes
                .get(&self.key)
                .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self))
            {
                routes.remove(&self.key);
            }
        });
    }
}

struct Child {
    frame: ICoreWebView2Frame2,
    parent: String,
    embed: String,
    pending: Cell<Option<u64>>,
    ready: Cell<Option<u64>>,
}

// The live watcher holds ICoreWebView2_3. A cast to a different version
// need not preserve the interface pointer, only the COM identity.
fn identity(core: &ICoreWebView2) -> Result<usize> {
    Ok(core.cast::<IUnknown>()?.as_raw() as usize)
}

fn source(core: &ICoreWebView2) -> Result<String> {
    let mut raw = PWSTR::null();
    let read = unsafe { core.Source(&mut raw) };
    let text = take_pwstr(raw);
    read?;
    Ok(text)
}

fn named(frame: &ICoreWebView2Frame2) -> bool {
    let mut raw = PWSTR::null();
    let read = unsafe { frame.Name(&mut raw) };
    take_pwstr(raw) == "astra-player" && read.is_ok()
}

impl Child {
    fn observe(self: &Rc<Self>, route: &Rc<Route>) -> Result<()> {
        let mut token = 0;
        let weak = Rc::downgrade(self);
        let starting = FrameNavigationStartingEventHandler::create(Box::new(move |_, args| {
            let Some(child) = weak.upgrade() else {
                return Ok(());
            };
            child.ready.set(None);
            child.pending.set(None);
            if let Some(args) = args {
                let mut raw = PWSTR::null();
                let mut id = 0;
                let read = unsafe { args.Uri(&mut raw) };
                if take_pwstr(raw) == child.embed
                    && read.is_ok()
                    && unsafe { args.NavigationId(&mut id) }.is_ok()
                {
                    child.pending.set(Some(id));
                }
            }
            Ok(())
        }));
        unsafe { self.frame.add_NavigationStarting(&starting, &mut token)? };

        // NavigationStarting alone may refer to a redirect or cancelled load.
        let weak = Rc::downgrade(self);
        let loading = FrameContentLoadingEventHandler::create(Box::new(move |_, args| {
            if let Some(child) = weak.upgrade() {
                let mut id = 0;
                let mut error = BOOL::default();
                let ready = args.is_some_and(|args| unsafe {
                    if args.NavigationId(&mut id).is_err() || child.pending.get() != Some(id) {
                        return false;
                    }
                    child.pending.set(None);
                    args.IsErrorPage(&mut error).is_ok() && !error.as_bool()
                });
                child.ready.set(ready.then_some(id));
            }
            Ok(())
        }));
        unsafe { self.frame.add_ContentLoading(&loading, &mut token)? };

        let weak = Rc::downgrade(self);
        let owner = Rc::downgrade(route);
        let destroyed = FrameDestroyedEventHandler::create(Box::new(move |_, _| {
            if let (Some(route), Some(child)) = (owner.upgrade(), weak.upgrade()) {
                child.ready.set(None);
                if route
                    .child
                    .borrow()
                    .as_ref()
                    .is_some_and(|c| Rc::ptr_eq(c, &child))
                {
                    route.child.take();
                }
            }
            Ok(())
        }));
        unsafe { self.frame.add_Destroyed(&destroyed, &mut token) }
    }
}

/// Register before the dedicated view's first navigation.
pub fn install(core: &ICoreWebView2) -> Result<()> {
    let view = core.cast::<ICoreWebView2_4>()?;
    let key = identity(core)?;
    let route = Rc::new(Route {
        key,
        claimed: Cell::new(false),
        child: RefCell::default(),
    });
    let mut token = 0;
    let weak = Rc::downgrade(&route);
    let reset = NavigationStartingEventHandler::create(Box::new(move |_, _| {
        if let Some(route) = weak.upgrade() {
            route.claimed.set(false);
            route.child.take();
        }
        Ok(())
    }));
    unsafe { core.add_NavigationStarting(&reset, &mut token)? };

    let weak = Rc::downgrade(&route);
    let created = FrameCreatedEventHandler::create(Box::new(move |sender, args| {
        // Only the WebView's direct frames are subscribed. A second frame
        // invalidates the route until the next top-level navigation.
        if route.claimed.replace(true) {
            route.child.take();
            return Ok(());
        }
        let (Some(core), Some(args)) = (sender, args) else {
            return Ok(());
        };
        let parent = source(&core)?;
        let Some(target) = model::player::local(&parent) else {
            return Ok(());
        };
        let frame = unsafe { args.Frame()? }.cast::<ICoreWebView2Frame2>()?;
        // Observe the initial navigation even if the name has not propagated
        // yet. Require the exact name at dispatch and again inside the frame.
        let child = Rc::new(Child {
            frame,
            parent,
            embed: target.embed(),
            pending: Cell::new(None),
            ready: Cell::new(None),
        });
        child.observe(&route)?;
        route.child.replace(Some(child));
        Ok(())
    }));
    unsafe { view.add_FrameCreated(&created, &mut token)? };
    ROUTES.with(|routes| routes.borrow_mut().insert(key, weak));
    Ok(())
}

/// Execute one application-supplied media expression, preserving its result.
pub fn execute(
    core: &ICoreWebView2,
    script: &HSTRING,
    handler: &ICoreWebView2ExecuteScriptCompletedHandler,
) -> Result<()> {
    dispatch(core, script, Some(handler), None)
}

pub(crate) fn command(
    core: &ICoreWebView2,
    script: &HSTRING,
    expected: Option<&str>,
) -> Result<()> {
    dispatch(core, script, None, expected)
}

fn active(core: &ICoreWebView2, expected: Option<&str>) -> Result<Option<Rc<Child>>> {
    let route = if ROUTES.with(|routes| routes.borrow().is_empty()) {
        None
    } else {
        let key = identity(core)?;
        ROUTES.with(|routes| routes.borrow().get(&key).and_then(Weak::upgrade))
    };
    let Some(route) = route else {
        if expected.is_some_and(|url| model::player::local(url).is_some()) {
            return Err(E_ACCESSDENIED.into());
        }
        return Ok(None);
    };
    let parent = source(core)?;
    if !parent.starts_with(model::player::ROOT) {
        if expected.is_some_and(|url| url != parent) {
            return Err(E_ACCESSDENIED.into());
        }
        return Ok(None);
    }
    let child = route.child.borrow().clone().ok_or(E_ACCESSDENIED)?;
    let mut destroyed = BOOL::default();
    unsafe { child.frame.IsDestroyed(&mut destroyed)? };
    if expected.is_some_and(|url| url != child.parent)
        || destroyed.as_bool()
        || parent != child.parent
        || !named(&child.frame)
        || child.ready.get().is_none()
    {
        return Err(E_ACCESSDENIED.into());
    }
    Ok(Some(child))
}

// Pin the document identity without extending the frame's lifetime.
pub(crate) struct Inspection {
    child: Weak<Child>,
    navigation: u64,
}

impl Inspection {
    pub(crate) fn begin(core: &ICoreWebView2) -> Result<Option<Self>> {
        let Some(child) = active(core, None)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            child: Rc::downgrade(&child),
            navigation: child.ready.get().ok_or(E_ACCESSDENIED)?,
        }))
    }

    pub(crate) fn embed(&self) -> Option<String> {
        let child = self.child.upgrade()?;
        (child.ready.get() == Some(self.navigation)).then(|| child.embed.clone())
    }

    pub(crate) fn current(&self) -> bool {
        self.child
            .upgrade()
            .is_some_and(|child| child.ready.get() == Some(self.navigation) && named(&child.frame))
    }
}

fn dispatch(
    core: &ICoreWebView2,
    script: &HSTRING,
    handler: Option<&ICoreWebView2ExecuteScriptCompletedHandler>,
    expected: Option<&str>,
) -> Result<()> {
    let Some(child) = active(core, expected)? else {
        return unsafe { core.ExecuteScript(script, handler) };
    };
    // Recheck in the renderer too. A same-document history change need not
    // raise NavigationStarting, and execution is asynchronous.
    let embed = serde_json::Value::from(child.embed.as_str());
    let text = script.to_string_lossy();
    let expression = text.trim().trim_end_matches(';');
    let guarded = HSTRING::from(format!(
        "(() => {{
            if (parent !== top || self === top || window.name !== 'astra-player'
                || location.ancestorOrigins[0] !== 'https://io.github.fahadarfin.astrabrowser'
                || location.href !== {embed}) return null;
            return (\n{expression}\n);
        }})()"
    ));
    unsafe { child.frame.ExecuteScript(&guarded, handler) }
}
