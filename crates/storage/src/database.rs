use crate::privacy;
use crate::rows::{self, Snapshot};
use model::State;
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, Transaction};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

mod download_sources;
mod reading_list;
pub use download_sources::{DownloadSource, MAX_DOWNLOAD_SOURCES};
pub use reading_list::ReadingItem;

pub(crate) type Published = Arc<Mutex<Weak<Snapshot>>>;

pub(crate) const LIVE_FILE: &str = "session.sqlite3";
pub(crate) const BACKUP_FILE: &str = "session-backups.sqlite3";
pub(crate) const DAMAGED_FILE: &str = "session-unreadable.sqlite3";
const BACKUP_LIMIT: i64 = 5;
// Keep recovery bounded even if a damaged database has accumulated extra
// rows or contains a huge value. Never rotate in a backup we would skip.
const MAX_BACKUP_BYTES: usize = 128 * 1024 * 1024;
const BACKUP_INTERVAL: Duration = Duration::from_secs(60);

pub(crate) struct Database {
    conn: Connection,
    directory: PathBuf,
    saved: Option<Arc<Snapshot>>,
    pub(crate) published: Published,
    backup_due: bool,
    last_backup: Option<Instant>,
}

enum OpenError {
    Sql(rusqlite::Error),
    InvalidRecords(String),
    Version(i64),
}

impl From<rusqlite::Error> for OpenError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

impl OpenError {
    fn physical_damage(&self) -> bool {
        matches!(
            self,
            Self::Sql(rusqlite::Error::SqliteFailure(error, _))
                if matches!(error.code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
        )
    }

    fn message(self) -> String {
        match self {
            Self::Sql(error) => sql_message(error),
            Self::InvalidRecords(error) => error,
            Self::Version(version) => {
                format!("Unsupported session database schema version {version}")
            }
        }
    }
}

impl Database {
    pub(crate) fn open(directory: &Path) -> Result<(Self, State, bool), String> {
        let live_path = directory.join(LIVE_FILE);
        let backup_path = directory.join(BACKUP_FILE);
        let mut restored = false;

        let (conn, saved, state) = match read_live(&live_path) {
            Ok((mut conn, saved, _)) if saved.is_none() => match read_backup(&backup_path)? {
                Some(backup) => {
                    let saved = repair(&mut conn, &backup)?;
                    restored = true;
                    (conn, Some(saved), backup)
                }
                None => (conn, saved, State::default()),
            },
            Ok(loaded) => loaded,
            Err(error)
                if error.physical_damage() || matches!(error, OpenError::InvalidRecords(_)) =>
            {
                let Some(backup) = read_backup(&backup_path)? else {
                    return Err(error.message());
                };
                // One malformed row can coexist with newer, valid data and an
                // import checkpoint. Restore into a fresh file only after the
                // entire live database has been retained for manual recovery.
                quarantine(directory)?;
                let mut conn = connect_live(&live_path).map_err(OpenError::message)?;
                let saved = repair(&mut conn, &backup)?;
                restored = true;
                (conn, Some(saved), backup)
            }
            Err(error) => return Err(error.message()),
        };

        let unclean = if restored {
            true
        } else {
            // A missing or malformed run marker does not invalidate the
            // decoded profile. Keep those rows and offer crash recovery.
            let dirty = conn
                .query_row(
                    "SELECT typeof(dirty) != 'integer' OR dirty != 0 FROM run_state WHERE id = 1",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .optional()
                .map_err(sql_message)?
                .unwrap_or(true);
            write_run_marker(&conn, true)?;
            dirty
        };
        let database = Self {
            conn,
            directory: directory.to_owned(),
            published: Arc::new(Mutex::new(
                saved.as_ref().map(Arc::downgrade).unwrap_or_default(),
            )),
            saved,
            backup_due: false,
            last_backup: None,
        };
        Ok((database, state, unclean))
    }

    fn publish(&mut self, next: Arc<Snapshot>, changed: bool) {
        // Keep the lock out of SQLite I/O and destruction of the previous snapshot.
        *self
            .published
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Arc::downgrade(&next);
        self.saved = Some(next);
        self.backup_due |= changed;
    }

    pub(crate) fn save(&mut self, next: &Arc<Snapshot>) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(sql_message)?;
        let changed = write_changes(&tx, next, self.saved.as_deref())?;
        tx.commit().map_err(sql_message)?;
        self.publish(Arc::clone(next), changed);
        Ok(())
    }

    pub(crate) fn checkpoint(
        &mut self,
        before: Snapshot,
        after: Option<Snapshot>,
    ) -> Result<(), String> {
        before.validate_zoom()?;
        let payload = rows::json(&before)?;
        let next = after.unwrap_or(before);
        let tx = self.conn.transaction().map_err(sql_message)?;
        let changed = write_changes(&tx, &next, self.saved.as_deref())?;
        let written = tx
            .execute(
                "INSERT INTO import_checkpoint (id, payload) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET payload = excluded.payload",
                [payload],
            )
            .map_err(sql_message)?;
        if written != 1 {
            return Err("Cannot save the import rollback point".into());
        }
        tx.commit().map_err(sql_message)?;
        self.publish(Arc::new(next), changed);
        Ok(())
    }

    pub(crate) fn has_import_checkpoint(&self) -> Result<bool, String> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM import_checkpoint WHERE id = 1)",
                [],
                |row| row.get(0),
            )
            .map_err(sql_message)
    }

    pub(crate) fn rollback(&mut self) -> Result<State, String> {
        let tx = self.conn.transaction().map_err(sql_message)?;
        let state = tx
            .query_row(
                "SELECT payload FROM import_checkpoint WHERE id = 1",
                [],
                |row| Ok(parse_snapshot(row.get_ref(0)?)),
            )
            .optional()
            .map_err(sql_message)?
            .ok_or("There is no import checkpoint to restore")??;
        let next = Snapshot::capture(&state, self.saved.as_deref());
        let changed = write_changes(&tx, &next, self.saved.as_deref())?;
        tx.execute("DELETE FROM import_checkpoint WHERE id = 1", [])
            .map_err(sql_message)?;
        tx.commit().map_err(sql_message)?;
        self.publish(Arc::new(next), changed);
        // If the last backup includes the import, back up the reinstated state on the next flush.
        self.last_backup = None;
        Ok(state)
    }

    pub(crate) fn backup(&mut self, force: bool) -> Result<(), String> {
        if !self.backup_due
            || (!force
                && self
                    .last_backup
                    .is_some_and(|time| time.elapsed() < BACKUP_INTERVAL))
        {
            return Ok(());
        }
        let snapshot = self.saved.as_deref().ok_or("Missing session snapshot")?;
        let Some(payload) = backup_json(snapshot, MAX_BACKUP_BYTES)? else {
            // An unchanged snapshot cannot succeed on retry. Wait for an
            // actual edit before trying again and allow clean shutdown.
            self.backup_due = false;
            self.last_backup = Some(Instant::now());
            return Err(
                "Live session saved. The backup exceeds 128 MiB. Existing backups were kept."
                    .into(),
            );
        };
        let path = self.directory.join(BACKUP_FILE);
        let mut conn = connect(&path, BACKUP_SCHEMA).map_err(OpenError::message)?;
        let tx = conn.transaction().map_err(sql_message)?;
        // Reuse the oldest snapshot's pages instead of allocating space for
        // a sixth full session. A failed insert rolls back the pruning too.
        tx.execute(
            "DELETE FROM snapshots WHERE id <=
                (SELECT id FROM snapshots ORDER BY id DESC LIMIT 1 OFFSET ?1)",
            [BACKUP_LIMIT - 1],
        )
        .map_err(sql_message)?;
        let inserted = tx
            .execute("INSERT INTO snapshots (payload) VALUES (?1)", [payload])
            .map_err(sql_message)?;
        if inserted != 1 {
            return Err("Session backup was not written".into());
        }
        tx.commit().map_err(sql_message)?;
        self.backup_due = false;
        self.last_backup = Some(Instant::now());
        Ok(())
    }

    pub(crate) fn clear_backups(&mut self) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM import_checkpoint", [])
            .map_err(sql_message)?;
        for file in std::iter::once(BACKUP_FILE.to_owned()).chain(quarantine_names()) {
            remove_if_exists(&self.directory.join(&file))?;
            remove_if_exists(&self.directory.join(format!("{file}-journal")))?;
        }
        self.backup_due = false;
        self.last_backup = None;
        Ok(())
    }

    pub(crate) fn mark_clean(&self) -> Result<(), String> {
        write_run_marker(&self.conn, false)
    }
}

fn read_live(path: &Path) -> Result<(Connection, Option<Arc<Snapshot>>, State), OpenError> {
    let conn = connect_live(path)?;
    let mut decoder = rows::Decoder::default();
    {
        let mut statement = conn.prepare(
            "SELECT kind, owner, position, payload FROM session_rows
             UNION ALL SELECT kind, owner, position, payload FROM session_feature_rows
             ORDER BY kind, owner, position",
        )?;
        let mut records = statement.query([])?;
        while let Some(row) = records.next()? {
            let key_part = |index: usize| {
                row.get_ref(index)?
                    .as_i64()
                    .map_err(|_| OpenError::InvalidRecords("Invalid session record key".into()))
            };
            let key = (key_part(0)?, key_part(1)?, key_part(2)?);
            let payload = row
                .get_ref(3)?
                .as_str()
                .map_err(|_| OpenError::InvalidRecords("Cannot read session record".into()))?;
            decoder
                .record(key, payload)
                .map_err(OpenError::InvalidRecords)?;
        }
    }
    let state = decoder.finish().map_err(OpenError::InvalidRecords)?;
    if state.is_none()
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM import_checkpoint)",
            [],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Err(OpenError::InvalidRecords("Missing session records".into()));
    }
    let saved = state
        .as_ref()
        .map(|state| Arc::new(Snapshot::capture(state, None)));
    Ok((conn, saved, state.unwrap_or_default()))
}

fn backup_json<T: serde::Serialize>(value: &T, limit: usize) -> Result<Option<String>, String> {
    let mut writer = BackupJson {
        bytes: Vec::new(),
        limit,
        exceeded: false,
    };
    let result = serde_json::to_writer(&mut writer, value);
    if writer.exceeded {
        return Ok(None);
    }
    let error = |_| "Cannot serialize session record".to_owned();
    result.map_err(error)?;
    String::from_utf8(writer.bytes)
        .map(Some)
        .map_err(|_| "Cannot serialize session record".into())
}

struct BackupJson {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl io::Write for BackupJson {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            self.exceeded = true;
            return Err(io::Error::other("Session backup size limit exceeded"));
        }
        let required = self.bytes.len() + bytes.len();
        if required > self.bytes.capacity() {
            // Geometric growth without allocating above the recovery limit.
            let capacity = self
                .bytes
                .capacity()
                .saturating_mul(2)
                .max(1024)
                .max(required)
                .min(self.limit);
            self.bytes.reserve_exact(capacity - self.bytes.len());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn parse_snapshot(value: rusqlite::types::ValueRef<'_>) -> Result<State, String> {
    let payload = value.as_str().map_err(|_| "Cannot read session snapshot")?;
    if !payload.trim_start().starts_with('{') {
        return Err("Expected a session snapshot object".into());
    }
    let mut state: State = rows::parse(payload)?;
    // State uses serde defaults to accept partial v1 snapshots. Only a
    // default result needs a second look to distinguish an empty or unrelated
    // object from an intentionally empty profile.
    if state == State::default() {
        let fields: std::collections::BTreeMap<String, serde::de::IgnoredAny> =
            rows::parse(payload)?;
        if !fields.keys().any(|key| {
            matches!(
                key.as_str(),
                "session" | "settings" | "bookmarks" | "history" | "inventory" | "bookmark_folders"
            )
        }) {
            return Err("Missing session snapshot fields".into());
        }
    }
    privacy::redact_restored_state(&mut state);
    Ok(state)
}

fn read_backup(path: &Path) -> Result<Option<State>, String> {
    if !path.try_exists().map_err(io_message)? {
        return Ok(None);
    }
    let conn = connect(path, BACKUP_SCHEMA).map_err(OpenError::message)?;
    let mut statement = conn
        // octet_length on a column checks the stored byte count without
        // first materializing a potentially enormous string in the reader.
        .prepare(
            "SELECT CASE WHEN typeof(payload) = 'text' AND octet_length(payload) <= ?1
                         THEN payload END
             FROM snapshots ORDER BY id DESC LIMIT ?2",
        )
        .map_err(sql_message)?;
    let mut records = statement
        .query(params![MAX_BACKUP_BYTES as i64, BACKUP_LIMIT])
        .map_err(sql_message)?;
    let mut invalid = false;
    while let Some(row) = records.next().map_err(sql_message)? {
        if let Ok(state) = parse_snapshot(row.get_ref(0).map_err(sql_message)?) {
            return Ok(Some(state));
        }
        invalid = true;
    }
    if invalid {
        return Err(
            "No readable backup among the latest five snapshots within the 128 MiB limit. The files were kept."
                .into(),
        );
    }
    Ok(None)
}

fn connect(path: &Path, initial_schema: &str) -> Result<Connection, OpenError> {
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(3))?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !matches!(version, 0 | 1) {
        return Err(OpenError::Version(version));
    }
    conn.execute_batch(
        "PRAGMA journal_mode = DELETE; PRAGMA synchronous = EXTRA; PRAGMA secure_delete = ON;",
    )?;
    if version == 0 {
        let tx = conn.transaction()?;
        tx.execute_batch(initial_schema)?;
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    }
    Ok(conn)
}

fn connect_live(path: &Path) -> Result<Connection, OpenError> {
    let conn = connect(path, LIVE_SCHEMA)?;
    // Keep new records readable by this version while older versions keep
    // using the original table with the same profile schema version.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_feature_rows (
            kind INTEGER NOT NULL,
            owner INTEGER NOT NULL,
            position INTEGER NOT NULL,
            payload TEXT NOT NULL,
            PRIMARY KEY (kind, owner, position)
         ) WITHOUT ROWID;",
    )?;
    Ok(conn)
}

fn repair(conn: &mut Connection, state: &State) -> Result<Arc<Snapshot>, String> {
    let next = Arc::new(Snapshot::capture(state, None));
    let tx = conn.transaction().map_err(sql_message)?;
    write_changes(&tx, &next, None)?;
    // An interruption after repair must still prompt for recovery on restart.
    write_run_marker(&tx, true)?;
    tx.commit().map_err(sql_message)?;
    Ok(next)
}

fn write_run_marker(conn: &Connection, dirty: bool) -> Result<(), String> {
    let updated = conn
        .execute(
            "INSERT INTO run_state (id, dirty) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET dirty = excluded.dirty",
            [dirty],
        )
        .map_err(sql_message)?;
    if updated != 1 {
        return Err("Missing session run marker".into());
    }
    Ok(())
}

fn write_changes(
    tx: &Transaction<'_>,
    next: &Snapshot,
    previous: Option<&Snapshot>,
) -> Result<bool, String> {
    let mut delete = tx
        .prepare_cached(
            "DELETE FROM session_rows WHERE kind = ?1 AND owner = ?2 AND position >= ?3",
        )
        .map_err(sql_message)?;
    let mut update = tx
        .prepare_cached(
            "INSERT INTO session_rows (kind, owner, position, payload) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(kind, owner, position) DO UPDATE SET payload = excluded.payload",
        )
        .map_err(sql_message)?;
    // Serialize and write one changed row at a time. The transaction still rolls
    // back every write on error, even when a later row fails to serialize.
    next.changes(previous, |(kind, owner, position), payload| {
        if matches!(
            kind,
            rows::BOOKMARK_BAR_ORDER | rows::SAVED_GROUPS | rows::SAVED_GROUP_TABS
        ) {
            return match payload {
                Some(payload) => tx
                    .prepare_cached(
                        "INSERT INTO session_feature_rows (kind, owner, position, payload) VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(kind, owner, position) DO UPDATE SET payload = excluded.payload",
                    )
                    .and_then(|mut update| update.execute(params![kind, owner, position, payload])),
                None => tx
                    .prepare_cached(
                        "DELETE FROM session_feature_rows WHERE kind = ?1 AND owner = ?2 AND position >= ?3",
                    )
                    .and_then(|mut delete| delete.execute(params![kind, owner, position])),
            }
            .map(drop)
            .map_err(sql_message);
        }
        match payload {
            Some(payload) => update.execute(params![kind, owner, position, payload]),
            None => delete.execute(params![kind, owner, position]),
        }
        .map(drop)
        .map_err(sql_message)
    })
}

fn quarantine_names() -> impl Iterator<Item = String> {
    std::iter::once(DAMAGED_FILE.to_owned())
        .chain((2..=BACKUP_LIMIT).map(|slot| format!("session-unreadable-{slot}.sqlite3")))
}

fn quarantine(directory: &Path) -> Result<(), String> {
    // The profile lock serializes recovery. Keep prior incidents for manual
    // recovery until the user explicitly clears backups or moves the files.
    let live = directory.join(LIVE_FILE);
    let journal = directory.join(format!("{LIVE_FILE}-journal"));
    for name in quarantine_names() {
        let destination = directory.join(&name);
        let saved_journal = directory.join(format!("{name}-journal"));
        if destination.try_exists().map_err(io_message)?
            || saved_journal.try_exists().map_err(io_message)?
        {
            continue;
        }
        let has_journal = journal.try_exists().map_err(io_message)?;
        if has_journal {
            fs::rename(&journal, &saved_journal).map_err(io_message)?;
        }
        if let Err(error) = fs::rename(&live, destination) {
            if has_journal {
                fs::rename(saved_journal, journal).map_err(io_message)?;
            }
            return Err(io_message(error));
        }
        return Ok(());
    }
    Err(format!(
        "Recovery paused to protect earlier damaged sessions. Move a session-unreadable database and its matching journal out of {} and try again.",
        directory.display()
    ))
}

fn remove_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_message(error)),
    }
}

fn io_message(error: io::Error) -> String {
    format!("Session files are unavailable ({error})")
}

fn sql_message(error: rusqlite::Error) -> String {
    // Connection-specific messages can include stored URLs and session data.
    // The SQLite error code describes the failure without formatting that data.
    match error.sqlite_error() {
        Some(code) => format!("Session database error ({code})"),
        None => "Session database error".into(),
    }
}

const LIVE_SCHEMA: &str = "
    CREATE TABLE run_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        dirty INTEGER NOT NULL CHECK (dirty IN (0, 1))
    );
    INSERT INTO run_state (id, dirty) VALUES (1, 0);
    CREATE TABLE session_rows (
        kind INTEGER NOT NULL,
        owner INTEGER NOT NULL,
        position INTEGER NOT NULL,
        payload TEXT NOT NULL,
        PRIMARY KEY (kind, owner, position)
    ) WITHOUT ROWID;
    CREATE TABLE import_checkpoint (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        payload TEXT NOT NULL
    );
";

const BACKUP_SCHEMA: &str = "
    CREATE TABLE snapshots (
        id INTEGER PRIMARY KEY,
        payload TEXT NOT NULL
    );
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_json_enforces_the_limit_on_encoded_bytes() {
        let value = ["long text", "café", "\u{0001}"];
        let expected = rows::json(&value).unwrap();
        assert_eq!(
            backup_json(&value, expected.len()).unwrap(),
            Some(expected.clone())
        );
        assert_eq!(backup_json(&value, expected.len() - 1).unwrap(), None);
    }

    #[test]
    fn failed_schema_initialization_rolls_back_ddl_and_can_retry() {
        let directory = crate::tests::Directory::new();
        let path = directory.0.join(LIVE_FILE);
        let conn = Connection::open(&path).unwrap();
        conn.execute("CREATE TABLE import_checkpoint (id INTEGER)", [])
            .unwrap();
        drop(conn);

        assert!(matches!(
            connect(&path, LIVE_SCHEMA),
            Err(OpenError::Sql(_))
        ));
        let conn = Connection::open(&path).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        let tables: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type = 'table'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, 0);
        assert_eq!(tables, 1);
        conn.execute("DROP TABLE import_checkpoint", []).unwrap();
        drop(conn);

        let conn =
            connect(&path, LIVE_SCHEMA).unwrap_or_else(|error| panic!("{}", error.message()));
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        let journal: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        let sync: i64 = conn
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 1);
        assert_eq!(journal, "delete");
        assert_eq!(sync, 3); // SQLITE synchronous EXTRA
    }

    #[test]
    fn close_retries_an_ignored_clean_marker_and_recreates_a_missing_marker() {
        let directory = crate::tests::Directory::new();
        let (store, mut state, _) = crate::Store::open(&directory.0).unwrap();
        state.session.new_window("https://new.invalid/".into());
        store.save_ref(&state).unwrap();
        store.flush().unwrap();

        let conn = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER ignore_clean BEFORE UPDATE ON run_state WHEN new.dirty = 0 BEGIN
                 SELECT RAISE(IGNORE);
             END;",
        )
        .unwrap();
        assert_eq!(store.close().unwrap_err(), "Missing session run marker");
        let dirty: bool = conn
            .query_row("SELECT dirty FROM run_state", [], |row| row.get(0))
            .unwrap();
        assert!(dirty);
        conn.execute_batch("DROP TRIGGER ignore_clean; DELETE FROM run_state;")
            .unwrap();
        drop(conn);

        store.close().unwrap();
        let (reopened, restored, dirty) = crate::Store::open(&directory.0).unwrap();
        assert_eq!(restored, state);
        assert!(!dirty);
        reopened.close().unwrap();
    }

    #[test]
    fn missing_marker_preserves_newer_live_rows_and_rearms_recovery() {
        let directory = crate::tests::Directory::new();
        let (mut database, mut state, _) = Database::open(&directory.0).unwrap();
        database
            .save(&Arc::new(Snapshot::capture(&state, None)))
            .unwrap();
        database.backup(true).unwrap();
        state.session.new_window("https://new.invalid/".into());
        database
            .save(&Arc::new(Snapshot::capture(&state, None)))
            .unwrap();
        database.conn.execute("DELETE FROM run_state", []).unwrap();
        drop(database);

        let (database, restored, dirty) = Database::open(&directory.0).unwrap();
        assert!(dirty);
        assert_eq!(restored, state);
        drop(database);
        assert!(Database::open(&directory.0).unwrap().2);
    }

    #[test]
    fn repeated_damage_keeps_each_original_until_explicit_cleanup() {
        let directory = crate::tests::Directory::new();
        let (mut database, state, _) = Database::open(&directory.0).unwrap();
        database
            .save(&Arc::new(Snapshot::capture(&state, None)))
            .unwrap();
        database.backup(true).unwrap();
        drop(database);
        let live = directory.0.join(LIVE_FILE);
        for (index, name) in quarantine_names().enumerate() {
            let original = format!("broken database {index}");
            fs::write(&live, original.as_bytes()).unwrap();
            let (_, restored, dirty) = Database::open(&directory.0).unwrap();
            assert_eq!(restored, state);
            assert!(dirty);
            assert_eq!(
                fs::read(directory.0.join(name)).unwrap(),
                original.as_bytes()
            );
        }
        fs::write(&live, b"additional damage").unwrap();
        assert!(Database::open(&directory.0).is_err());
        assert_eq!(fs::read(&live).unwrap(), b"additional damage");
        assert_eq!(
            fs::read(directory.0.join(DAMAGED_FILE)).unwrap(),
            b"broken database 0"
        );
        fs::remove_file(directory.0.join(DAMAGED_FILE)).unwrap();
        let (mut database, _, _) = Database::open(&directory.0).unwrap();
        database.clear_backups().unwrap();
        assert!(quarantine_names().all(|name| !directory.0.join(name).exists()));
    }

    #[test]
    fn backs_up_at_most_five_snapshots() {
        let directory = crate::tests::Directory::new();
        let (mut database, mut state, _) = Database::open(&directory.0).unwrap();
        for id in 1..=8 {
            state.session.next_id = id;
            database
                .save(&Arc::new(Snapshot::capture(&state, None)))
                .unwrap();
            database.backup(true).unwrap();
        }
        let conn = Connection::open(directory.0.join(BACKUP_FILE)).unwrap();
        let count: i64 = conn
            .query_row("SELECT count(*) FROM snapshots", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 5);
        assert_eq!(
            read_backup(&directory.0.join(BACKUP_FILE)).unwrap(),
            Some(state)
        );
    }

    #[test]
    fn interrupted_rotation_preserves_all_five_snapshots_and_retries_once() {
        let directory = crate::tests::Directory::new();
        let (mut database, mut state, _) = Database::open(&directory.0).unwrap();
        for id in 1..=5 {
            state.session.next_id = id;
            database
                .save(&Arc::new(Snapshot::capture(&state, None)))
                .unwrap();
            database.backup(true).unwrap();
        }

        let conn = Connection::open(directory.0.join(BACKUP_FILE)).unwrap();
        let saved_ids = || {
            let mut query = conn
                .prepare("SELECT payload FROM snapshots ORDER BY id")
                .unwrap();
            let mut records = query.query([]).unwrap();
            let mut ids = Vec::new();
            while let Some(row) = records.next().unwrap() {
                let state = parse_snapshot(row.get_ref(0).unwrap()).unwrap();
                ids.push(state.session.next_id);
            }
            ids
        };
        conn.execute_batch(
            "CREATE TRIGGER fail_rotation BEFORE INSERT ON snapshots
             WHEN (SELECT count(*) FROM snapshots) = 4 BEGIN
                 SELECT RAISE(ABORT, json_extract(NEW.payload, '$.settings.home'));
             END;",
        )
        .unwrap();
        state.session.next_id = 6;
        state.settings.home = "https://backup-import.invalid/private-home".into();
        database
            .save(&Arc::new(Snapshot::capture(&state, None)))
            .unwrap();
        let error = database.backup(true).unwrap_err();
        assert!(error.contains("constraint failed"));
        assert!(!error.contains("backup-import.invalid"));
        assert_eq!(saved_ids(), [1, 2, 3, 4, 5]);
        conn.execute_batch("DROP TRIGGER fail_rotation").unwrap();
        database.backup(true).unwrap();
        database.backup(true).unwrap();
        assert_eq!(saved_ids(), [2, 3, 4, 5, 6]);
    }
}
