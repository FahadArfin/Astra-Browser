use super::{initialize_registry, reviewed_pages, valid_id, PAGE_REGISTRY};
use engine::extensions::{self, Item, PageKind};
use model::{Settings, ToolbarExtension};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;

pub(crate) fn sanitize(settings: &mut Settings) {
    let mut seen = HashSet::new();
    settings
        .extension_pins
        .retain(|id| valid_id(id) && seen.insert(id.clone()));
}

pub(super) fn reviewed_pin(item: &Item) -> Option<ToolbarExtension> {
    let pages = reviewed_pages(item)?;
    pages.extension_url(&item.id, PageKind::Popup)?;
    Some(ToolbarExtension {
        id: item.id.as_bytes().try_into().ok()?,
        name: super::extension_name(item),
    })
}

pub(super) fn report_inventory(items: &[Item]) {
    let inventory = items.iter().filter_map(reviewed_pin).collect();
    crate::queue(crate::Msg::ExtensionPinInventory(inventory));
}

pub(crate) fn check_inventory(
    core: &ICoreWebView2,
    settings: &Settings,
    cleanup: impl FnOnce() + 'static,
) {
    initialize_registry(settings);
    extensions::list(core, move |result| {
        if let Ok(items) = result {
            report_inventory(&items);
        }
        crate::queue(crate::Msg::Exec(Box::new(cleanup)));
    });
}

fn has_popup(id: &str) -> bool {
    PAGE_REGISTRY.with(|registry| {
        registry
            .borrow()
            .as_ref()
            .and_then(|pages| pages.get(id))
            .is_some_and(|pages| pages.has(PageKind::Popup))
    })
}

pub(crate) fn update_visible(settings: &mut Settings, inventory: &[ToolbarExtension]) -> bool {
    let candidates: HashMap<_, _> = inventory
        .iter()
        .map(|pin| (pin.id.as_slice(), pin))
        .collect();
    let pins: Arc<[_]> = settings
        .extension_pins
        .iter()
        .filter(|id| has_popup(id))
        .filter_map(|id| candidates.get(id.as_bytes()).map(|&pin| pin.clone()))
        .collect();
    if pins == settings.toolbar_extensions {
        return false;
    }
    settings.toolbar_extensions = pins;
    true
}

pub(crate) fn set(settings: &mut Settings, key: [u8; 32], name: Option<String>) {
    let Ok(id) = std::str::from_utf8(&key) else {
        return;
    };
    let mut candidates = settings.toolbar_extensions.to_vec();
    candidates.retain(|pin| pin.id != key);
    match name {
        Some(name) if has_popup(id) => {
            if !settings.extension_pins.iter().any(|pin| pin == id) {
                settings.extension_pins.push(id.to_owned());
            }
            candidates.push(ToolbarExtension { id: key, name });
        }
        Some(_) => {}
        None => settings.extension_pins.retain(|pin| pin != id),
    }
    update_visible(settings, &candidates);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_pins_require_a_current_inventory_match_and_restorable_popup() {
        let [plain, hash, missing] = (*b"abc").map(|letter| {
            let pin = ToolbarExtension {
                id: [letter; 32],
                name: char::from(letter).to_string(),
            };
            let id = String::from_utf8(pin.id.to_vec()).unwrap();
            (id, pin)
        });
        let mut settings = Settings {
            extension_pins: vec![hash.0.clone(), plain.0.clone(), missing.0.clone()],
            extension_pages: [
                (plain.0, [None, Some("popup.html".into())]),
                (hash.0, [None, Some("popup.html#/needs-review".into())]),
                (missing.0, [None, Some("popup.html".into())]),
            ]
            .into(),
            ..Settings::default()
        };
        initialize_registry(&settings);
        assert!(update_visible(&mut settings, &[plain.1.clone(), hash.1]));
        assert_eq!(
            &*settings.toolbar_extensions,
            std::slice::from_ref(&plain.1)
        );
        assert!(update_visible(&mut settings, &[]));
        assert_eq!(settings.extension_pins.len(), 3);
        set(&mut settings, plain.1.id, None);
        assert_eq!(settings.extension_pins.len(), 2);
    }
}
