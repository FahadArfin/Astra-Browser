use super::Layout;
use crate::{px, rect};
use model::{Action, BookmarkBarMode, Tab};
use std::rc::Rc;

#[derive(Debug, PartialEq, Eq)]
pub struct BookmarkButton {
    pub title: String,
    /// Favicon lookup is restricted to the origin of a saved link. A folder has no origin.
    pub origin: Option<String>,
}

pub(super) fn visible(mode: BookmarkBarMode, active: Option<&Tab>) -> bool {
    match mode {
        BookmarkBarMode::Always => true,
        BookmarkBarMode::Hidden => false,
        BookmarkBarMode::NewTabOnly => active.is_none_or(|tab| tab.url.is_empty()),
    }
}

impl Layout {
    pub(super) fn place_bookmark_bar(
        &mut self,
        height: i32,
        dpi: u32,
        compact: bool,
        buttons: Rc<[BookmarkButton]>,
    ) {
        let d = |n| px(n, dpi);
        let toolbar = self.toolbar;
        let top = toolbar.bottom;
        let bottom = (top + d(if compact { 28 } else { 32 })).min(height);
        if bottom <= top + d(4) || toolbar.right - toolbar.left < d(36) {
            return;
        }
        self.bookmark_bar = rect(toolbar.left, top, toolbar.right, bottom);
        let mut x = toolbar.left + d(8);
        let right = toolbar.right - d(8);
        let overflow = d(28);
        let (top, bottom) = (top + d(2), bottom - d(3));
        for (index, button) in buttons.iter().enumerate() {
            let title_width: i32 = button
                .title
                .chars()
                .take(24)
                .map(|ch| if ch.is_ascii() { 7 } else { 12 })
                .sum();
            let width = d((36 + title_width).clamp(64, 164));
            let reserve = if index + 1 < buttons.len() {
                overflow
            } else {
                0
            };
            if x + width + reserve > right {
                self.add(
                    rect(right - overflow, top, right, bottom),
                    Action::BookmarkBarOverflow,
                );
                break;
            }
            self.add(
                rect(x, top, x + width, bottom),
                Action::BookmarkBarItem(index),
            );
            x += width + d(2);
        }
        if buttons.is_empty() {
            self.add(
                rect(x, top, (x + d(152)).min(right), bottom),
                Action::BookmarkBarOverflow,
            );
        }
        self.bookmark_buttons = buttons;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::{Settings, Window};

    #[test]
    fn new_tab_mode_does_not_move_regular_or_private_page_bounds() {
        let mut window = Window {
            active: 1,
            tabs: vec![Tab {
                id: 1,
                ..Tab::default()
            }],
            ..Window::default()
        };
        let settings = Settings {
            bookmark_bar: BookmarkBarMode::NewTabOnly,
            ..Settings::default()
        };
        let layout = |window: &Window, private, fullscreen| {
            crate::layout_with_privacy(960, 720, 144, window, &settings, fullscreen, private)
        };
        let home = layout(&window, false, false);
        assert!(home.bookmark_bar.bottom > home.bookmark_bar.top);
        assert_eq!(home.content.top, home.bookmark_bar.bottom);
        assert_eq!(layout(&window, true, false).bookmark_bar.bottom, 0);
        assert_eq!(layout(&window, false, true).bookmark_bar.bottom, 0);
        window.tabs[0].url = "https://example.com/".into();
        let web = layout(&window, false, false);
        assert_eq!(web.bookmark_bar.bottom, 0);
        assert_eq!(web.content.top, web.toolbar_bottom());
    }

    #[test]
    fn bookmark_overflow_and_split_headers_get_non_overlapping_hit_targets() {
        let tab = |id| Tab {
            id,
            url: "https://example.com/".into(),
            ..Tab::default()
        };
        let window = Window {
            active: 1,
            split: Some(2),
            tabs: vec![tab(1), tab(2)],
            ..Window::default()
        };
        let settings = Settings {
            bookmark_bar: BookmarkBarMode::Always,
            ..Settings::default()
        };
        let bookmarks = (0..10)
            .map(|index| BookmarkButton {
                title: format!("Bookmark {index} with a long title"),
                origin: None,
            })
            .collect();
        let layout = crate::layout_with_tools(
            800,
            580,
            144,
            &window,
            &settings,
            false,
            crate::LayoutTools {
                bookmarks,
                ..Default::default()
            },
        );
        let headers = layout.headers.unwrap();
        assert_eq!(headers[0].top, layout.bookmark_bar.bottom);
        assert_eq!(layout.content.top, headers[0].bottom);
        assert_eq!(layout.second.unwrap().top, layout.content.top);
        let buttons: Vec<_> = layout
            .hits
            .iter()
            .filter(|(_, action)| {
                matches!(
                    action,
                    Action::BookmarkBarItem(_) | Action::BookmarkBarOverflow
                )
            })
            .collect();
        assert!(buttons.len() >= 2);
        assert_eq!(buttons.last().unwrap().1, Action::BookmarkBarOverflow);
        assert!(buttons
            .windows(2)
            .all(|pair| pair[0].0.right <= pair[1].0.left));
    }
}
