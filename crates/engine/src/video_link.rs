use crate::{DocumentStamp, View};
use model::{navigation, player, youtube};
use std::rc::Rc;
use webview2_com::{
    take_pwstr, ContextMenuRequestedEventHandler, CustomItemSelectedEventHandler,
    Microsoft::Web::WebView2::Win32::*,
};
use windows::core::{w, Interface, Result, BOOL, PCWSTR, PWSTR};

pub enum Command {
    CopyClean(String),
    OpenClassicReddit(String),
    OpenVideo(String),
    EstimatedDislikes(youtube::VideoId),
}

#[derive(Clone)]
pub struct MenuStamp {
    pub document: DocumentStamp,
    placement: u64,
}

impl MenuStamp {
    pub fn is_current(&self) -> bool {
        self.document.is_current()
            && self
                .document
                .navigation
                .upgrade()
                .is_some_and(|navigation| navigation.link_menu_placement.get() == self.placement)
    }
}

/// Register once per ordinary view. The callback must enqueue the request and
/// return so the shell can handle it after the WebView2 callback completes.
pub fn register(
    view: &View,
    allow_video: bool,
    classic_reddit: fn(&str) -> Option<String>,
    callback: impl Fn(Command, MenuStamp) + 'static,
) {
    let Ok(core) = view.core.cast::<ICoreWebView2_11>() else {
        return;
    };
    // Keep the external player handoff disabled for native InPrivate profiles.
    let allow_video = allow_video
        && unsafe {
            view.core
                .cast::<ICoreWebView2_13>()
                .and_then(|core| core.Profile())
                .is_ok_and(|profile| {
                    let mut private = BOOL::default();
                    profile.IsInPrivateModeEnabled(&mut private).is_ok() && !private.as_bool()
                })
        };

    let navigation = Rc::downgrade(&view.navigation);
    let callback = Rc::new(callback);
    let handler = ContextMenuRequestedEventHandler::create(Box::new(move |core, args| {
        let (Some(core), Some(args), Some(current)) = (core, args, navigation.upgrade()) else {
            return Ok(());
        };
        let stamp = MenuStamp {
            document: DocumentStamp {
                navigation: navigation.clone(),
                revision: current.revision.get(),
                committed: false,
            },
            placement: current.link_menu_placement.get(),
        };
        if stamp.is_current() {
            let _ =
                append_link_commands(&core, &args, stamp, allow_video, classic_reddit, &callback);
        }
        Ok(())
    }));
    let mut token = 0;
    // The view's controller releases this handler when it closes.
    let _ = unsafe { core.add_ContextMenuRequested(&handler, &mut token) };
}

fn append_link_commands(
    core: &ICoreWebView2,
    args: &ICoreWebView2ContextMenuRequestedEventArgs,
    stamp: MenuStamp,
    allow_video: bool,
    classic_reddit: fn(&str) -> Option<String>,
    callback: &Rc<impl Fn(Command, MenuStamp) + 'static>,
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
        // Signed and sensitive URLs retain WebView2's ordinary copy command.
        let clean = navigation::clean(&uri);
        if clean.is_empty() {
            return Ok(());
        }

        let menu = args.MenuItems()?;
        let env = core
            .cast::<ICoreWebView2_2>()?
            .Environment()?
            .cast::<ICoreWebView2Environment9>()?;

        let index = after_copy_link(&menu)?;
        if let Some(video) = youtube::video_id(&uri) {
            let _ = insert_command(
                &menu,
                &env,
                index,
                w!("Estimated YouTube dislikes…"),
                Command::EstimatedDislikes(video),
                stamp.clone(),
                callback,
            );
        }
        if let Some(website) = allow_video.then(|| player::focused_website(&uri)).flatten() {
            let _ = insert_command(
                &menu,
                &env,
                index,
                w!("Open video in WebRust2…"),
                Command::OpenVideo(website),
                stamp.clone(),
                callback,
            );
        }
        if let Some(url) = classic_reddit(&uri) {
            let _ = insert_command(
                &menu,
                &env,
                index,
                w!("Open link in Old Reddit"),
                Command::OpenClassicReddit(url),
                stamp.clone(),
                callback,
            );
        }
        insert_command(
            &menu,
            &env,
            index,
            w!("Copy clean link"),
            Command::CopyClean(clean),
            stamp,
            callback,
        )
    }
}

unsafe fn after_copy_link(menu: &ICoreWebView2ContextMenuItemCollection) -> Result<u32> {
    let mut count = 0;
    menu.Count(&mut count)?;
    for index in 0..count {
        let Ok(item) = menu.GetValueAtIndex(index) else {
            continue;
        };
        let mut raw = PWSTR::null();
        let status = item.Name(&mut raw);
        let name = take_pwstr(raw);
        // Item names are invariant. Some Evergreen builds use a different
        // name for Copy link. The native label can still identify it on
        // English desktops. It is only a position hint, never an action ID.
        if status.is_ok()
            && matches!(
                name.as_str(),
                "copyLink"
                    | "copyLinkAddress"
                    | "copyLinkLocation"
                    | "copyLinkToClipboard"
                    | "copyLinkUrl"
            )
        {
            return Ok(index + 1);
        }
        if status.is_ok() && !matches!(name.as_str(), "extension" | "custom") {
            let mut raw = PWSTR::null();
            let status = item.Label(&mut raw);
            let label = take_pwstr(raw);
            if status.is_ok()
                && matches!(
                    label.replace('&', "").trim(),
                    "Copy link" | "Copy link address"
                )
            {
                return Ok(index + 1);
            }
        }
    }
    Ok(count)
}

fn insert_command(
    menu: &ICoreWebView2ContextMenuItemCollection,
    env: &ICoreWebView2Environment9,
    index: u32,
    label: PCWSTR,
    action: Command,
    stamp: MenuStamp,
    callback: &Rc<impl Fn(Command, MenuStamp) + 'static>,
) -> Result<()> {
    unsafe {
        let command =
            env.CreateContextMenuItem(label, None, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND)?;

        // Bind the action and target to this menu. A later request gets a new command.
        let callback = Rc::downgrade(callback);
        let mut selection = Some((action, stamp));
        let selected = CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
            let Some((action, stamp)) = selection.take() else {
                return Ok(());
            };
            if let Some(callback) = callback.upgrade().filter(|_| stamp.is_current()) {
                callback(action, stamp);
            }
            Ok(())
        }));
        let mut token = 0;
        command.add_CustomItemSelected(&selected, &mut token)?;
        menu.InsertValueAtIndex(index, &command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_the_view_invalidates_the_menu_without_invalidating_its_document() {
        let navigation = Rc::new(crate::Navigation::default());
        let stamp = MenuStamp {
            document: DocumentStamp {
                navigation: Rc::downgrade(&navigation),
                revision: navigation.revision.get(),
                committed: false,
            },
            placement: navigation.link_menu_placement.get(),
        };
        assert!(stamp.is_current());

        navigation.link_menu_placement.set(2);
        assert!(stamp.document.is_current());
        assert!(!stamp.is_current());
    }
}
