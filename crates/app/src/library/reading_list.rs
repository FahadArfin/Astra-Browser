use super::{choose_action, open_link, pick_paged_rows_from, title_or_url};
use model::State;
use storage::Store;
use ui::dialog::{choose_with_icons, info, ChoiceIcon};
use windows_sys::Win32::Foundation::HWND;

const TITLE: &str = "Reading list";
const REGULAR_PROFILE: &str = "The reading list is available in a regular Astra window.";

pub(crate) fn save_current_to_reading_list(
    state: &State,
    wid: u64,
    store: Option<&Store>,
) -> Result<bool, String> {
    let store = store.ok_or(REGULAR_PROFILE)?;
    let tab = state
        .session
        .window(wid)
        .and_then(|window| window.active_tab())
        .filter(|tab| !tab.failed)
        .ok_or("Open a web page to save it to the reading list.")?;
    store.save_reading_item(&tab.url, &tab.title)
}

#[derive(Clone)]
enum ListChoice {
    Save,
    Item(usize),
}

#[derive(Clone)]
enum ItemChoice {
    Open,
    Mark,
    Remove,
}

pub(crate) fn show_reading_list(
    hwnd: HWND,
    state: &mut State,
    wid: u64,
    store: Option<&Store>,
) -> Result<Option<u64>, String> {
    let store = store.ok_or(REGULAR_PROFILE)?;
    let mut page = 0;
    loop {
        let items = store.reading_list()?;
        let description = if items.is_empty() {
            "No pages saved yet."
        } else {
            ""
        };
        let choice = pick_paged_rows_from(
            |rows, icons| choose_with_icons(hwnd, TITLE, description, rows, None, icons),
            &[("Save current page", ListChoice::Save, ChoiceIcon::Add)],
            items.len(),
            &mut page,
            |index| {
                let item = &items[index];
                let status = if item.read { "Read" } else { "Unread" };
                let label = title_or_url(&item.title, &item.url);
                (format!("{status}  ·  {label}"), ChoiceIcon::Page)
            },
            ListChoice::Item,
        );
        match choice {
            Some(ListChoice::Save) => match save_current_to_reading_list(state, wid, Some(store)) {
                Ok(true) => page = 0,
                Ok(false) => info(hwnd, TITLE, "This page is already in your reading list."),
                Err(error) => info(hwnd, TITLE, &error),
            },
            Some(ListChoice::Item(index)) => {
                let item = &items[index];
                let title = title_or_url(&item.title, &item.url);
                let mark = if item.read {
                    "Mark as unread"
                } else {
                    "Mark as read"
                };
                match choose_action(
                    hwnd,
                    &title,
                    &[
                        ("Open in a new tab", ItemChoice::Open, ChoiceIcon::Page),
                        (mark, ItemChoice::Mark, ChoiceIcon::Bookmark),
                        (
                            "Remove from reading list",
                            ItemChoice::Remove,
                            ChoiceIcon::Warning,
                        ),
                    ],
                ) {
                    Some(ItemChoice::Open) => return Ok(open_link(state, wid, &item.url)),
                    Some(ItemChoice::Mark) => store.mark_reading_item(&item.url, !item.read)?,
                    Some(ItemChoice::Remove) => store.remove_reading_item(&item.url)?,
                    None => {}
                }
            }
            None => return Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{save_current_to_reading_list, State, REGULAR_PROFILE};

    #[test]
    fn reading_list_refuses_a_save_without_a_regular_profile_store() {
        let mut state = State::default();
        let wid = state
            .session
            .new_window("https://example.invalid/private".to_owned());
        assert_eq!(
            save_current_to_reading_list(&state, wid, None),
            Err(REGULAR_PROFILE.into())
        );
    }
}
