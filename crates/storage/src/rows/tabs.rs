use super::{privacy, Changes, PAGE};
use model::{navigation::credentials::redact_archived_tab, Tab};
use serde::Serialize;
use std::sync::Arc;

// The packed page stores byte offsets. Borrowed rows use those same fields
// as UTF-8 slices and serialize with the existing model::Tab field names.
#[derive(Serialize, PartialEq)]
struct Row<T> {
    id: u64,
    url: T,
    title: T,
    pinned: bool,
    muted: bool,
    keep_awake: bool,
    group: Option<u64>,
    workspace: T,
    scroll: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed_order: Option<u64>,
}

impl<T> Row<T> {
    fn with_text<U>(&self, url: U, title: U, workspace: U) -> Row<U> {
        Row {
            id: self.id,
            url,
            title,
            pinned: self.pinned,
            muted: self.muted,
            keep_awake: self.keep_awake,
            group: self.group,
            workspace,
            scroll: self.scroll,
            closed_order: self.closed_order,
        }
    }
}

impl<'a> From<&'a Tab> for Row<&'a str> {
    fn from(tab: &'a Tab) -> Self {
        Self {
            id: tab.id,
            url: &tab.url,
            title: &tab.title,
            pinned: tab.pinned,
            muted: tab.muted,
            keep_awake: tab.keep_awake,
            group: tab.group,
            workspace: &tab.workspace,
            scroll: tab.scroll,
            closed_order: tab.closed_order,
        }
    }
}

pub(super) struct Rows {
    text: String,
    offsets: Vec<Row<usize>>,
}

impl Rows {
    fn with_capacity(bytes: usize, count: usize) -> Self {
        Self {
            text: String::with_capacity(bytes),
            offsets: Vec::with_capacity(count),
        }
    }

    fn pack(tabs: &[Tab]) -> Self {
        let bytes = tabs
            .iter()
            .map(|tab| tab.url.len() + tab.title.len() + tab.workspace.len())
            .sum();
        let mut rows = Self::with_capacity(bytes, tabs.len());
        for tab in tabs {
            rows.push(Row::from(tab));
        }
        rows
    }

    fn push(&mut self, row: Row<&str>) {
        let url = self.text.len();
        self.text.push_str(row.url);
        let title = self.text.len();
        self.text.push_str(row.title);
        let workspace = self.text.len();
        self.text.push_str(row.workspace);
        self.offsets.push(row.with_text(url, title, workspace));
    }

    fn iter(&self) -> impl Iterator<Item = Row<&str>> {
        self.offsets.iter().enumerate().map(|(index, start)| {
            let end = self
                .offsets
                .get(index + 1)
                .map_or(self.text.len(), |next| next.url);
            start.with_text(
                &self.text[start.url..start.title],
                &self.text[start.title..start.workspace],
                &self.text[start.workspace..end],
            )
        })
    }

    fn redacted_copy(&self, scratch: &mut Tab) -> Option<Self> {
        let mut replacement: Option<Self> = None;
        for (index, row) in self.iter().enumerate() {
            if privacy::record_needs_review(row.url, row.title) {
                row.url.clone_into(&mut scratch.url);
                row.title.clone_into(&mut scratch.title);
                scratch.scroll = row.scroll;
                redact_archived_tab(scratch);
                if row.url != scratch.url
                    || row.title != scratch.title
                    || row.scroll != scratch.scroll
                {
                    let rows = replacement.get_or_insert_with(|| {
                        let mut rows = Self::with_capacity(self.text.len(), self.offsets.len());
                        for prefix in self.iter().take(index) {
                            rows.push(prefix);
                        }
                        rows
                    });
                    let mut redacted =
                        row.with_text(scratch.url.as_str(), scratch.title.as_str(), row.workspace);
                    redacted.scroll = scratch.scroll;
                    rows.push(redacted);
                    continue;
                }
            }
            if let Some(rows) = &mut replacement {
                rows.push(row);
            }
        }
        if let Some(rows) = &mut replacement {
            rows.text.shrink_to_fit();
        }
        replacement
    }
}

#[derive(Clone)]
pub(super) struct TabPage {
    pub(super) items: Arc<Rows>,
    redacted: bool,
}

pub(super) struct TabPages(pub(super) Vec<TabPage>);

impl TabPages {
    pub(super) fn capture(tabs: &[Tab], previous: Option<&Self>) -> Self {
        Self(
            tabs.chunks(PAGE)
                .enumerate()
                .map(|(index, chunk)| {
                    if let Some(page) = previous.and_then(|old| old.0.get(index)) {
                        if page.items.iter().eq(chunk.iter().map(Row::from)) {
                            return page.clone();
                        }
                    }
                    TabPage {
                        items: Arc::new(Rows::pack(chunk)),
                        redacted: false,
                    }
                })
                .collect(),
        )
    }

    pub(super) fn redact(&mut self, scratch: &mut Tab) {
        for page in &mut self.0 {
            if !page.redacted {
                if let Some(rows) = page.items.redacted_copy(scratch) {
                    page.items = Arc::new(rows);
                }
                page.redacted = true;
            }
        }
    }

    fn len(&self) -> usize {
        self.0.last().map_or(0, |last| {
            (self.0.len() - 1) * PAGE + last.items.offsets.len()
        })
    }
}

impl Serialize for TabPages {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().flat_map(|page| page.items.iter()))
    }
}

impl Changes<'_> {
    pub(super) fn tabs(
        &mut self,
        kind: i64,
        owner: i64,
        tabs: &TabPages,
        previous: Option<&TabPages>,
    ) -> Result<(), String> {
        for (index, page) in tabs.0.iter().enumerate() {
            let old = previous.and_then(|pages| pages.0.get(index));
            if old.is_some_and(|prior| Arc::ptr_eq(&prior.items, &page.items)) {
                continue;
            }
            let mut before = old.into_iter().flat_map(|prior| prior.items.iter());
            for (i, row) in page.items.iter().enumerate() {
                self.item(
                    (kind, owner, (index * PAGE + i) as i64),
                    &row,
                    before.next().as_ref(),
                )?;
            }
        }
        if previous.is_some_and(|old| old.len() > tabs.len()) {
            self.write((kind, owner, tabs.len() as i64), None)?;
        }
        Ok(())
    }
}
