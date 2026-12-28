use crate::{DocumentStamp, View};
use model::player;
use std::rc::Rc;
use webview2_com::{
    take_pwstr, ContextMenuRequestedEventHandler, CustomItemSelectedEventHandler,
    Microsoft::Web::WebView2::Win32::*,
};
use windows::core::{w, Interface, Result, BOOL, PWSTR};

/// Register once per ordinary view. The callback must enqueue the request and
/// return so the shell can handle it after the WebView2 callback completes.
pub fn register(view: &View, callback: impl Fn(String, DocumentStamp) + 'static) {
    let Ok(core) = view.core.cast::<ICoreWebView2_11>() else {
        return;
    };
    let profile = unsafe {
        view.core
            .cast::<ICoreWebView2_13>()
            .and_then(|core| core.Profile())
    };
    let Ok(profile) = profile else {
        return;
    };
    let mut private = BOOL::default();
    if unsafe { profile.IsInPrivateModeEnabled(&mut private) }.is_err() || private.as_bool() {
        return;
    }

    let navigation = Rc::downgrade(&view.navigation);
    let callback = Rc::new(callback);
    let handler = ContextMenuRequestedEventHandler::create(Box::new(move |core, args| {
        let (Some(core), Some(args), Some(current)) = (core, args, navigation.upgrade()) else {
            return Ok(());
        };
        let stamp = DocumentStamp {
            navigation: navigation.clone(),
            revision: current.revision.get(),
        };
        if stamp.is_current() {
            let _ = append_video_command(&core, &args, stamp, &callback);
        }
        Ok(())
    }));
    let mut token = 0;
    // The view's controller releases this handler when it closes.
    let _ = unsafe { core.add_ContextMenuRequested(&handler, &mut token) };
}

fn append_video_command(
    core: &ICoreWebView2,
    args: &ICoreWebView2ContextMenuRequestedEventArgs,
    stamp: DocumentStamp,
    callback: &Rc<impl Fn(String, DocumentStamp) + 'static>,
) -> Result<()> {
    // WebView2 supplies all menu targets and owns the menu display on this STA.
    unsafe {
        let mut handled = BOOL::default();
        args.Handled(&mut handled)?;
        if handled.as_bool() {
            return Ok(());
        }
        let target = args.ContextMenuTarget()?;
        let mut has_link = BOOL::default();
        target.HasLinkUri(&mut has_link)?;
        if !has_link.as_bool() {
            return Ok(());
        }
        let mut raw = PWSTR::null();
        let link = target.LinkUri(&mut raw);
        let uri = take_pwstr(raw);
        link?;
        let Some(website) = player::focused_website(&uri) else {
            return Ok(());
        };

        let menu = args.MenuItems()?;
        let mut count = 0;
        menu.Count(&mut count)?;
        let env = core
            .cast::<ICoreWebView2_2>()?
            .Environment()?
            .cast::<ICoreWebView2Environment9>()?;
        let command = env.CreateContextMenuItem(
            w!("Open video in WebRust2…"),
            None,
            COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
        )?;

        // Bind the canonical URL to this menu. A later request gets a new command.
        let callback = Rc::downgrade(callback);
        let mut selection = Some((website, stamp));
        let selected = CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
            let Some((website, stamp)) = selection.take() else {
                return Ok(());
            };
            if let Some(callback) = callback.upgrade().filter(|_| stamp.is_current()) {
                callback(website, stamp);
            }
            Ok(())
        }));
        let mut token = 0;
        command.add_CustomItemSelected(&selected, &mut token)?;
        menu.InsertValueAtIndex(count, &command)
    }
}
