use super::inside;
use model::{Link, State};
use std::collections::{HashSet, VecDeque};
use std::mem::{size_of, take};

const MAX_DELETIONS: usize = 20;
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct BookmarkUndo {
    deletions: VecDeque<Deletion>,
    bytes: usize,
}

struct Deletion {
    bookmarks: Vec<(usize, Link)>,
    folders: Vec<(usize, String)>,
    bytes: usize,
}

impl BookmarkUndo {
    pub(super) fn is_empty(&self) -> bool {
        self.deletions.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.deletions.clear();
        self.bytes = 0;
    }

    pub(super) fn delete_bookmark(&mut self, state: &mut State, index: usize) -> bool {
        self.record(vec![(index, state.bookmarks.remove(index))], Vec::new())
    }

    pub(super) fn delete_folder(&mut self, state: &mut State, path: &str) -> bool {
        let bookmarks = extract_rows(&mut state.bookmarks, |link| inside(&link.folder, path));
        let folders = extract_rows(&mut state.bookmark_folders, |folder| inside(folder, path));
        self.record(bookmarks, folders)
    }

    fn record(&mut self, bookmarks: Vec<(usize, Link)>, folders: Vec<(usize, String)>) -> bool {
        if bookmarks.is_empty() && folders.is_empty() {
            return true;
        }
        let bytes = bookmarks.capacity() * size_of::<(usize, Link)>()
            + folders.capacity() * size_of::<(usize, String)>()
            + bookmarks
                .iter()
                .map(|(_, link)| {
                    link.url.capacity() + link.title.capacity() + link.folder.capacity()
                })
                .sum::<usize>()
            + folders
                .iter()
                .map(|(_, path)| path.capacity())
                .sum::<usize>();
        if bytes > MAX_BYTES {
            self.clear();
            return false;
        }
        while self.deletions.len() >= MAX_DELETIONS || self.bytes + bytes > MAX_BYTES {
            self.bytes -= self
                .deletions
                .pop_front()
                .expect("undo limit exceeded")
                .bytes;
        }
        self.bytes += bytes;
        self.deletions.push_back(Deletion {
            bookmarks,
            folders,
            bytes,
        });
        true
    }

    pub(super) fn restore(&mut self, state: &mut State) {
        if let Some(mut deletion) = self.deletions.pop_back() {
            self.bytes -= deletion.bytes;
            if !deletion.bookmarks.is_empty() {
                let existing: HashSet<_> = state.bookmarks.iter().map(bookmark_key).collect();
                deletion
                    .bookmarks
                    .retain(|(_, link)| !existing.contains(&bookmark_key(link)));
                restore_rows(&mut state.bookmarks, deletion.bookmarks);
            }
            if !deletion.folders.is_empty() {
                let existing: HashSet<_> =
                    state.bookmark_folders.iter().map(String::as_str).collect();
                deletion
                    .folders
                    .retain(|(_, path)| !existing.contains(path.as_str()));
                restore_rows(&mut state.bookmark_folders, deletion.folders);
            }
        }
    }
}

fn bookmark_key(link: &Link) -> (&str, &str) {
    (&link.url, &link.folder)
}

fn extract_rows<T: Default>(
    rows: &mut Vec<T>,
    mut matches: impl FnMut(&T) -> bool,
) -> Vec<(usize, T)> {
    let mut removed = Vec::new();
    let mut next = 0;
    rows.retain_mut(|row| {
        let index = next;
        next += 1;
        if matches(row) {
            removed.push((index, take(row)));
            false
        } else {
            true
        }
    });
    removed
}

fn restore_rows<T>(rows: &mut Vec<T>, mut removed: Vec<(usize, T)>) {
    match removed.len() {
        0 => return,
        1 => {
            if let Some((index, row)) = removed.pop() {
                rows.insert(index.min(rows.len()), row);
            }
            return;
        }
        _ => {}
    }
    let original = take(rows);
    rows.reserve_exact(original.len() + removed.len());
    let mut current = original.into_iter();
    for (index, row) in removed {
        rows.extend(current.by_ref().take(index.saturating_sub(rows.len())));
        rows.push(row);
    }
    rows.extend(current);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bookmark(title: &str, folder: &str) -> Link {
        Link {
            url: format!("https://example.test/{title}"),
            title: title.into(),
            folder: folder.into(),
            timestamp: 7,
        }
    }

    #[test]
    fn undo_restores_single_and_nested_folder_deletions_in_reverse_order() {
        let mut state = State {
            bookmarks: vec![
                bookmark("first", ""),
                bookmark("second", "Work"),
                bookmark("third", "Workshop"),
                bookmark("fourth", "Work/Child"),
            ],
            bookmark_folders: ["Work", "Workshop", "Work/Child/Empty"]
                .map(String::from)
                .to_vec(),
            ..State::default()
        };
        let original = state.clone();
        let mut undo = BookmarkUndo::default();
        assert!(undo.delete_folder(&mut state, "Work"));
        assert_eq!(state.bookmark_folders, ["Workshop"]);
        assert_eq!(
            state.bookmarks,
            [bookmark("first", ""), bookmark("third", "Workshop")]
        );
        assert!(undo.delete_bookmark(&mut state, 0));
        undo.restore(&mut state);
        assert_eq!(state.bookmarks[0], original.bookmarks[0]);
        undo.restore(&mut state);
        assert_eq!(state, original);
        assert!(undo.is_empty());
    }

    #[test]
    fn undo_keeps_an_existing_replacement_and_only_restores_missing_rows() {
        let mut state = State {
            bookmarks: vec![bookmark("page", "Work"), bookmark("other", "Work/Nested")],
            bookmark_folders: vec!["Work".into(), "Work/Empty".into()],
            ..State::default()
        };
        let mut undo = BookmarkUndo::default();
        assert!(undo.delete_folder(&mut state, "Work"));
        let mut replacement = bookmark("page", "Work");
        replacement.title = "Replacement".into();
        state.bookmarks.push(replacement.clone());
        state.bookmark_folders.push("Work".into());
        undo.restore(&mut state);
        assert_eq!(
            state.bookmarks,
            [replacement, bookmark("other", "Work/Nested")]
        );
        assert_eq!(state.bookmark_folders, ["Work", "Work/Empty"]);
    }

    #[test]
    fn undo_retains_bounded_session_history_and_can_forget_deletions() {
        let mut state = State {
            bookmarks: (0..=MAX_DELETIONS)
                .map(|index| bookmark(&index.to_string(), ""))
                .collect(),
            ..State::default()
        };
        let mut undo = BookmarkUndo::default();
        while !state.bookmarks.is_empty() {
            assert!(undo.delete_bookmark(&mut state, 0));
        }
        assert_eq!(undo.deletions.len(), MAX_DELETIONS);
        undo.restore(&mut state);
        assert_eq!(state.bookmarks, [bookmark(&MAX_DELETIONS.to_string(), "")]);

        state.bookmarks[0].title = String::with_capacity(MAX_BYTES);
        assert!(!undo.delete_bookmark(&mut state, 0));
        assert!(undo.is_empty());
        state.bookmarks.push(bookmark("another", ""));
        assert!(undo.delete_bookmark(&mut state, 0));
        undo.clear();
        undo.restore(&mut state);
        assert!(state.bookmarks.is_empty());
        assert_eq!(undo.bytes, 0);
    }
}
