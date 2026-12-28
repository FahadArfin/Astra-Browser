use super::{privacy, Changes, Link, PAGE};
use serde::Serialize;
use std::sync::Arc;

// A committed history page owns one UTF-8 buffer for all its fields. Boundaries
// come from String::len after each append, so even embedded NULs round-trip.
struct Offset {
    url: usize,
    title: usize,
    folder: usize,
    timestamp: i64,
}

pub(super) struct Rows {
    text: String,
    offsets: Vec<Offset>,
}

#[derive(Serialize, PartialEq)]
struct Row<'a> {
    url: &'a str,
    title: &'a str,
    folder: &'a str,
    timestamp: i64,
}

impl<'a> From<&'a Link> for Row<'a> {
    fn from(link: &'a Link) -> Self {
        Self {
            url: &link.url,
            title: &link.title,
            folder: &link.folder,
            timestamp: link.timestamp,
        }
    }
}

impl Rows {
    fn pack(links: &[Link]) -> Self {
        let bytes = links
            .iter()
            .map(|link| link.url.len() + link.title.len() + link.folder.len())
            .sum();
        let mut rows = Self {
            text: String::with_capacity(bytes),
            offsets: Vec::with_capacity(links.len()),
        };
        for link in links {
            rows.push(Row::from(link));
        }
        rows
    }

    fn push(&mut self, row: Row<'_>) {
        let url = self.text.len();
        self.text.push_str(row.url);
        let title = self.text.len();
        self.text.push_str(row.title);
        let folder = self.text.len();
        self.text.push_str(row.folder);
        self.offsets.push(Offset {
            url,
            title,
            folder,
            timestamp: row.timestamp,
        });
    }

    fn row(&self, index: usize) -> Row<'_> {
        let start = &self.offsets[index];
        let end = self
            .offsets
            .get(index + 1)
            .map_or(self.text.len(), |next| next.url);
        Row {
            url: &self.text[start.url..start.title],
            title: &self.text[start.title..start.folder],
            folder: &self.text[start.folder..end],
            timestamp: start.timestamp,
        }
    }

    fn iter(&self) -> impl Iterator<Item = Row<'_>> {
        (0..self.offsets.len()).map(move |i| self.row(i))
    }

    // Redaction runs on the worker. Rebuild only on the first actual change,
    // leaving a shared, as-loaded snapshot intact for the database diff.
    fn redacted_copy(&self, scratch: &mut Link) -> Option<Self> {
        let mut replacement: Option<Self> = None;
        for (index, row) in self.iter().enumerate() {
            if privacy::record_needs_review(row.url, row.title) {
                row.url.clone_into(&mut scratch.url);
                row.title.clone_into(&mut scratch.title);
                privacy::redact_link(scratch);
                if row.url != scratch.url || row.title != scratch.title {
                    let rows = replacement.get_or_insert_with(|| {
                        let mut rows = Self {
                            text: String::with_capacity(self.text.len()),
                            offsets: Vec::with_capacity(self.offsets.len()),
                        };
                        for prefix in self.iter().take(index) {
                            rows.push(prefix);
                        }
                        rows
                    });
                    rows.push(Row {
                        url: &scratch.url,
                        title: &scratch.title,
                        ..row
                    });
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
pub(super) struct LinkPage {
    pub(super) items: Arc<Rows>,
    redacted: bool,
}

pub(super) struct LinkPages(pub(super) Vec<LinkPage>);

impl LinkPages {
    pub(super) fn capture(links: &[Link], previous: Option<&Self>) -> Self {
        Self(
            links
                .chunks(PAGE)
                .enumerate()
                .map(|(index, chunk)| {
                    if let Some(page) = previous.and_then(|old| old.0.get(index)) {
                        if page.items.iter().eq(chunk.iter().map(Row::from)) {
                            return page.clone();
                        }
                    }
                    LinkPage {
                        items: Arc::new(Rows::pack(chunk)),
                        redacted: false,
                    }
                })
                .collect(),
        )
    }

    pub(super) fn redact(&mut self) {
        let mut scratch = Link::default();
        for page in &mut self.0 {
            if !page.redacted {
                if let Some(rows) = page.items.redacted_copy(&mut scratch) {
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

impl Serialize for LinkPages {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().flat_map(|page| page.items.iter()))
    }
}

impl Changes {
    pub(super) fn links(
        &mut self,
        kind: i64,
        links: &LinkPages,
        previous: Option<&LinkPages>,
    ) -> Result<(), String> {
        for (index, page) in links.0.iter().enumerate() {
            let old = previous.and_then(|pages| pages.0.get(index));
            if old.is_some_and(|prior| Arc::ptr_eq(&prior.items, &page.items)) {
                continue;
            }
            let mut before = old.into_iter().flat_map(|prior| prior.items.iter());
            for (i, row) in page.items.iter().enumerate() {
                self.item(
                    (kind, 0, (index * PAGE + i) as i64),
                    &row,
                    before.next().as_ref(),
                )?;
            }
        }
        if previous.is_some_and(|old| old.len() > links.len()) {
            self.truncations.push((kind, 0, links.len() as i64));
        }
        Ok(())
    }
}
