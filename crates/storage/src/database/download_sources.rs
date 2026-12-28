use super::{params, sql_message, Database};

pub const MAX_DOWNLOAD_SOURCES: usize = 8;

/// A selected source's session-tab ID and canonical page fingerprint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadSource {
    pub tab_id: u64,
    pub page: [u8; 32],
}

impl Database {
    pub(crate) fn download_sources(&self) -> Result<Vec<DownloadSource>, String> {
        if !self.has_download_sources_table()? {
            return Ok(Vec::new());
        }
        // Guard against stale rows and keep the bound even after manual edits.
        let mut query = self
            .conn
            .prepare(
                "SELECT tab_id, page FROM download_sources
                 WHERE expires > unixepoch() AND tab_id > 0 AND length(page) = 32
                 ORDER BY expires DESC, tab_id DESC LIMIT ?1",
            )
            .map_err(sql_message)?;
        let rows = query
            .query_map([MAX_DOWNLOAD_SOURCES as i64], |row| {
                let id: i64 = row.get(0)?;
                Ok(DownloadSource {
                    tab_id: u64::try_from(id)
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, id))?,
                    page: row.get(1)?,
                })
            })
            .map_err(sql_message)?;
        rows.collect::<rusqlite::Result<_>>().map_err(sql_message)
    }

    pub(crate) fn remember_download_sources(
        &mut self,
        sources: Vec<DownloadSource>,
    ) -> Result<(), String> {
        if sources.is_empty() {
            return Ok(());
        }
        // This optional table is additive to existing profiles and independent
        // of session backup/import snapshots. Older builds can still read the DB.
        let tx = self.conn.transaction().map_err(sql_message)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS download_sources (
                tab_id INTEGER PRIMARY KEY CHECK (tab_id > 0),
                page BLOB NOT NULL CHECK (length(page) = 32),
                expires INTEGER NOT NULL
            ) STRICT;
            DELETE FROM download_sources WHERE expires <= unixepoch();",
        )
        .map_err(sql_message)?;
        for source in sources.into_iter().take(MAX_DOWNLOAD_SOURCES) {
            let id = i64::try_from(source.tab_id)
                .map_err(|_| "The tab identifier is outside the database range.")?;
            tx.execute(
                "INSERT INTO download_sources (tab_id, page, expires)
                 VALUES (?1, ?2, unixepoch('now', '+7 days'))
                 ON CONFLICT(tab_id) DO UPDATE SET page = excluded.page, expires = excluded.expires",
                params![id, &source.page[..]],
            )
            .map_err(sql_message)?;
        }
        tx.execute(
            "DELETE FROM download_sources WHERE tab_id IN (
                SELECT tab_id FROM download_sources ORDER BY expires DESC, tab_id DESC
                LIMIT -1 OFFSET ?1
            )",
            [MAX_DOWNLOAD_SOURCES as i64],
        )
        .map_err(sql_message)?;
        tx.commit().map_err(sql_message)
    }

    pub(crate) fn clear_download_sources(&self) -> Result<(), String> {
        self.conn
            .execute_batch("DROP TABLE IF EXISTS download_sources;")
            .map_err(sql_message)
    }

    fn has_download_sources_table(&self) -> Result<bool, String> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema
                 WHERE name = 'download_sources' AND type = 'table')",
                [],
                |row| row.get(0),
            )
            .map_err(sql_message)
    }
}
