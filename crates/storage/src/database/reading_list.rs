use super::{params, sql_message, Database};
use model::navigation::{
    credentials::{redact_url, sensitive_title},
    storable_url,
};

/// A page saved to the regular profile's reading list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadingItem {
    pub url: String,
    pub title: String,
    pub read: bool,
}

impl Database {
    pub(crate) fn reading_list(&self) -> Result<Vec<ReadingItem>, String> {
        if !self.has_reading_list()? {
            return Ok(Vec::new());
        }
        let mut query = self
            .conn
            .prepare("SELECT url, title, is_read FROM reading_list ORDER BY is_read, id DESC")
            .map_err(sql_message)?;
        let rows = query
            .query_map([], |row| {
                Ok(ReadingItem {
                    url: row.get(0)?,
                    title: row.get(1)?,
                    read: row.get(2)?,
                })
            })
            .map_err(sql_message)?;
        let mut items = Vec::new();
        for row in rows {
            let mut item = row.map_err(sql_message)?;
            if safe_address(&item.url).is_some_and(|canonical| canonical == item.url) {
                item.title = safe_title(&item.title);
                items.push(item);
            }
        }
        Ok(items)
    }

    pub(crate) fn save_reading_item(&mut self, url: &str, title: &str) -> Result<bool, String> {
        let url =
            safe_address(url).ok_or("Open an HTTP or HTTPS page without sign-in credentials.")?;
        let title = safe_title(title);
        // Keep this additive table independent of session and import rollback snapshots.
        let tx = self.conn.transaction().map_err(sql_message)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS reading_list (
                id INTEGER PRIMARY KEY,
                url TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL,
                is_read INTEGER NOT NULL CHECK (is_read IN (0, 1))
            ) STRICT;",
        )
        .map_err(sql_message)?;
        let inserted = tx
            .execute(
                "INSERT INTO reading_list (url, title, is_read)
                 VALUES (?1, ?2, 0) ON CONFLICT(url) DO NOTHING",
                params![url, title],
            )
            .map_err(sql_message)?;
        tx.commit().map_err(sql_message)?;
        Ok(inserted == 1)
    }

    pub(crate) fn mark_reading_item(&self, url: &str, read: bool) -> Result<(), String> {
        if self.has_reading_list()? {
            self.conn
                .execute(
                    "UPDATE reading_list SET is_read = ?1 WHERE url = ?2 AND is_read != ?1",
                    params![read, url],
                )
                .map_err(sql_message)?;
        }
        Ok(())
    }

    pub(crate) fn remove_reading_item(&self, url: &str) -> Result<(), String> {
        if self.has_reading_list()? {
            self.conn
                .execute("DELETE FROM reading_list WHERE url = ?1", [url])
                .map_err(sql_message)?;
        }
        Ok(())
    }

    fn has_reading_list(&self) -> Result<bool, String> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                 WHERE name = 'reading_list' AND type = 'table')",
                [],
                |row| row.get(0),
            )
            .map_err(sql_message)
    }
}

fn safe_address(raw: &str) -> Option<String> {
    let url = storable_url(raw)?;
    // Parsing can discard path segments before inspecting the canonical URL.
    if url.as_str() != raw && redact_url(&mut raw.to_owned()) {
        return None;
    }
    Some(url.into())
}

fn safe_title(title: &str) -> String {
    if sensitive_title(title) {
        return String::new();
    }
    let title: String = title
        .trim()
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(512)
        .collect();
    if sensitive_title(&title) {
        return String::new();
    }
    title
}

#[cfg(test)]
mod tests {
    use crate::{tests::Directory, Store};

    #[test]
    fn reading_list_survives_reopen_and_isolated_profile_mutations() {
        let profile = Directory::new();
        let other_profile = Directory::new();
        let (store, state, _) = Store::open(&profile.0).unwrap();
        let (other, _, _) = Store::open(&other_profile.0).unwrap();
        let first = "https://example.invalid/first";
        let second = "https://example.invalid/second";

        assert!(store.reading_list().unwrap().is_empty());
        assert!(store
            .save_reading_item("https://EXAMPLE.invalid/first", "First")
            .unwrap());
        assert!(store.save_reading_item(second, "Second").unwrap());
        store.mark_reading_item(first, true).unwrap();
        assert!(!store.save_reading_item(first, "Duplicate").unwrap());
        assert!(other.reading_list().unwrap().is_empty());
        let items = store.reading_list().unwrap();
        assert_eq!(items[0].url, second);
        assert!(items[1].read);

        store.checkpoint(state).unwrap();
        store.mark_reading_item(first, false).unwrap();
        store.remove_reading_item(second).unwrap();
        store.rollback().unwrap();
        store.close().unwrap();

        let (reopened, _, _) = Store::open(&profile.0).unwrap();
        let items = reopened.reading_list().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].url, first);
        assert_eq!(items[0].title, "First");
        assert!(!items[0].read);
        reopened.close().unwrap();
        other.close().unwrap();
    }

    #[test]
    fn reading_list_rejects_unsafe_addresses_and_drops_sensitive_titles() {
        let profile = Directory::new();
        let (store, _, _) = Store::open(&profile.0).unwrap();
        assert!(store
            .save_reading_item("https://example.invalid/?access_token=secret", "Sign in")
            .is_err());
        assert!(store
            .save_reading_item("file:///example.html", "Local document")
            .is_err());
        let url = "https://example.invalid/article";
        assert!(store
            .save_reading_item(url, "https://example.invalid/?access_token=secret")
            .unwrap());
        let items = store.reading_list().unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].title.is_empty());
        store.close().unwrap();
    }
}
