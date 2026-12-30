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
    CopyHighlight(String),
    SearchSelection(String),
    CopyImageUrl(String),
    ReverseImageSearch(String),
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
            let _ = append_commands(&core, &args, stamp, allow_video, classic_reddit, &callback);
        }
        Ok(())
    }));
    let mut token = 0;
    // The view's controller releases this handler when it closes.
    let _ = unsafe { core.add_ContextMenuRequested(&handler, &mut token) };
}

fn append_commands(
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
        let link = (read_flag(|value| target.HasLinkUri(value)) == Some(true))
            .then(|| read_text(|value| target.LinkUri(value)))
            .flatten();
        let selection = (read_flag(|value| target.HasSelection(value)) == Some(true)
            && read_flag(|value| target.IsEditable(value)) == Some(false))
        .then(|| read_text(|value| target.SelectionText(value)))
        .flatten()
        .filter(|text| !text.trim().is_empty());
        let mut kind = COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND::default();
        let image = (target.Kind(&mut kind).is_ok()
            && kind == COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_IMAGE
            && read_flag(|value| target.HasSourceUri(value)) == Some(true))
        .then(|| read_text(|value| target.SourceUri(value)))
        .flatten()
        .filter(|source| navigation::web_url(source).is_some());
        if link.is_none() && selection.is_none() && image.is_none() {
            return Ok(());
        }

        let menu = args.MenuItems()?;
        let env = core
            .cast::<ICoreWebView2_2>()?
            .Environment()?
            .cast::<ICoreWebView2Environment9>()?;

        let insert = |index, label, action| {
            insert_command(&menu, &env, index, label, action, stamp.clone(), callback)
        };
        if let Some(uri) = link.as_deref() {
            let _ = append_link_commands(&menu, uri, allow_video, classic_reddit, &insert);
        }
        if let Some(selection) = selection {
            let (index, _) = after_native_item(&menu, &["copy"], &[])?;
            let (_, has_highlight) = after_native_item(
                &menu,
                &["copyLinkToHighlight", "copyLinkToHighlightedText"],
                &["Copy link to highlight", "Copy link to highlighted text"],
            )?;
            if !has_highlight
                && read_flag(|value| target.IsRequestedForMainFrame(value)) == Some(true)
            {
                if let Some(url) = read_text(|value| target.PageUri(value))
                    .and_then(|page| navigation::text_fragment(&page, &selection))
                {
                    let _ = insert(
                        index,
                        w!("Copy link to highlighted text"),
                        Command::CopyHighlight(url),
                    );
                }
            }
            let _ = insert(
                index,
                w!("Search selected text"),
                Command::SearchSelection(selection),
            );
        }
        if let Some(uri) = image {
            let (index, has_copy_image_url) = after_native_item(
                &menu,
                &["copyImageLink", "copyImageAddress", "copyImageUrl"],
                &["Copy image link", "Copy image address", "Copy image URL"],
            )?;
            let index = if has_copy_image_url {
                index
            } else {
                after_native_item(&menu, &["copyImage"], &[])?.0
            };
            if crate::image_search::is_public_image_url(&uri) {
                let _ = insert(
                    index,
                    w!("Search image with TinEye…"),
                    Command::ReverseImageSearch(uri.clone()),
                );
            }
            if !has_copy_image_url {
                let _ = insert(index, w!("Copy image URL"), Command::CopyImageUrl(uri));
            }
        }
        Ok(())
    }
}

fn read_flag(read: impl FnOnce(&mut BOOL) -> Result<()>) -> Option<bool> {
    let mut raw = BOOL::default();
    read(&mut raw).ok()?;
    Some(raw.as_bool())
}

fn read_text(read: impl FnOnce(&mut PWSTR) -> Result<()>) -> Option<String> {
    let mut raw = PWSTR::null();
    let result = read(&mut raw);
    let text = take_pwstr(raw);
    result.ok().map(|()| text)
}

fn append_link_commands(
    menu: &ICoreWebView2ContextMenuItemCollection,
    uri: &str,
    allow_video: bool,
    classic_reddit: fn(&str) -> Option<String>,
    insert: &impl Fn(u32, PCWSTR, Command) -> Result<()>,
) -> Result<()> {
    // Signed and sensitive URLs retain WebView2's ordinary copy command.
    let clean = navigation::clean(uri);
    if clean.is_empty() {
        return Ok(());
    }
    let (index, _) = unsafe {
        after_native_item(
            menu,
            &[
                "copyLink",
                "copyLinkAddress",
                "copyLinkLocation",
                "copyLinkToClipboard",
                "copyLinkUrl",
            ],
            &["Copy link", "Copy link address"],
        )?
    };
    if let Some(video) = youtube::video_id(uri) {
        let _ = insert(
            index,
            w!("Estimated YouTube dislikes…"),
            Command::EstimatedDislikes(video),
        );
    }
    if let Some(website) = allow_video.then(|| player::focused_website(uri)).flatten() {
        let _ = insert(
            index,
            w!("Open video in WebRust2…"),
            Command::OpenVideo(website),
        );
    }
    if let Some(url) = classic_reddit(uri) {
        let _ = insert(
            index,
            w!("Open link in Old Reddit"),
            Command::OpenClassicReddit(url),
        );
    }
    insert(index, w!("Copy clean link"), Command::CopyClean(clean))
}

unsafe fn after_native_item(
    menu: &ICoreWebView2ContextMenuItemCollection,
    names: &[&str],
    labels: &[&str],
) -> Result<(u32, bool)> {
    let mut count = 0;
    menu.Count(&mut count)?;
    for index in 0..count {
        let Ok(item) = menu.GetValueAtIndex(index) else {
            continue;
        };
        let Some(name) = read_text(|value| item.Name(value)) else {
            continue;
        };
        if names.contains(&name.as_str()) {
            return Ok((index + 1, true));
        }
        // Names are invariant. A native English label covers runtime variants.
        if !labels.is_empty()
            && !matches!(name.as_str(), "extension" | "custom")
            && read_text(|value| item.Label(value))
                .is_some_and(|label| labels.contains(&label.replace('&', "").trim()))
        {
            return Ok((index + 1, true));
        }
    }
    Ok((count, false))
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
