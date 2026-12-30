use super::*;
use crate::database::{BACKUP_FILE, LIVE_FILE};
use model::{ClosedGroupLocation, Group, Link, Tab, Window};
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) struct Directory(pub(crate) PathBuf);

impl Directory {
    pub(crate) fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "astra-session-test-{}-{now}-{id}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        Self(directory)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> State {
    let tab = Tab {
        id: 11,
        url: "https://example.invalid/tab".into(),
        title: "Draft".into(),
        pinned: true,
        muted: true,
        keep_awake: true,
        scroll: 405,
        group: Some(50),
        workspace: "Research".into(),
        ..Tab::default()
    };
    let another = Tab {
        id: 12,
        ..Tab::default()
    };
    let group = Group {
        auto_name: Some(true),
        id: 50,
        name: "Reading".into(),
        color: "blue".into(),
        collapsed: true,
    };
    let window = Window {
        id: 1,
        tabs: vec![tab.clone(), another],
        active: 11,
        groups: vec![group],
        workspace: "Research".into(),
        split: Some(12),
        streaming_pair: Some([12, 11]),
        bounds: Some([10, 20, 850, 600]),
        ..Window::default()
    };
    let link = Link {
        url: "https://example.invalid/bookmark".into(),
        title: "Bookmark".into(),
        folder: "Research".into(),
        timestamp: 17,
    };
    let mut state = State::default();
    state.session.windows = vec![
        window.clone(),
        Window {
            id: 2,
            ..Window::default()
        },
    ];
    state.session.closed = vec![tab];
    state.session.closed_windows = vec![window];
    state.session.next_id = 51;
    state.settings.vertical = true;
    state.inventory.push("example extension".into());
    state.bookmarks.push(link.clone());
    state.history.push(link);
    state.bookmark_folders.push("Research".into());
    state.bookmark_folders.push("Empty Folder".into());
    state
}

#[test]
fn profile_upgrade_keeps_library_order_saved_groups_and_sidebar_independent() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let mut state = fixture();
    store.save(state.clone()).unwrap();
    store.close().unwrap();
    let (store, original, _) = Store::open(&directory.0).unwrap();
    assert_eq!(state, original);
    state.settings.bookmark_bar = model::BookmarkBarMode::NewTabOnly;
    state.bookmark_bar_order = vec![
        model::BookmarkBarKey::Folder("Empty Folder".into()),
        model::BookmarkBarKey::Folder("Research".into()),
    ];
    state.session.windows[0].side_panel = Some(model::SidePanelSection::ReadingList);
    state.session.saved_groups.push(model::SavedGroup {
        source_group: 50,
        name: "Reading".into(),
        color: "blue".into(),
        active: 0,
        tabs: vec![state.session.windows[0].tabs[0].clone()],
    });
    store.save(state.clone()).unwrap();
    store.close().unwrap();
    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(state, restored);
    state.session.saved_groups.clear();
    state.bookmark_bar_order.reverse();
    store.save(state.clone()).unwrap();
    store.close().unwrap();
    let (store, after_delete, _) = Store::open(&directory.0).unwrap();
    assert_eq!(state, after_delete);
    store.close().unwrap();
}

#[test]
fn save_and_restore_preserves_recent_close_order_and_group_location() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let mut state = fixture();
    state.session.closed[0].closed_order = Some(8);
    state.session.closed_windows[0].closed_order = Some(9);
    state.session.closed_windows[0].closed_group = Some(ClosedGroupLocation {
        window: 2,
        pinned_position: 0,
        unpinned_position: 1,
    });
    store.save(state.clone()).unwrap();
    store.close().unwrap();

    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(restored, state);
    store.close().unwrap();
}

#[test]
fn restores_order_layout_and_clean_exit_state() {
    let directory = Directory::new();
    let (store, initial, unclean) = Store::open(&directory.0).unwrap();
    assert_eq!(initial, State::default());
    assert!(!unclean);
    let expected = fixture();
    let mut volatile = expected.clone();
    volatile.session.windows[0].tabs[0].loading = true;
    volatile.session.windows[0].tabs[0].audio = true;
    volatile.session.windows[0].tabs[0].failed = true;
    store.save(volatile).unwrap();
    store.close().unwrap();

    let (reopened, restored, unclean) = Store::open(&directory.0).unwrap();
    assert_eq!(expected, restored);
    assert!(!unclean);
    reopened.close().unwrap();
}

#[test]
fn reports_unclean_run_and_refuses_another_profile_writer() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    assert!(Store::open(&directory.0).is_err());
    store.save(fixture()).unwrap();
    store.flush().unwrap();
    drop(store);

    let (reopened, state, unclean) = Store::open(&directory.0).unwrap();
    assert!(unclean);
    assert_eq!(state, fixture());
    reopened.close().unwrap();
}

#[test]
fn import_checkpoint_survives_restart_and_is_consumed_by_rollback() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let original = fixture();
    let mut latest = original.clone();
    latest.session.windows[0].tabs.reverse();
    latest.session.windows.pop();
    store.save(original.clone()).unwrap();
    store.checkpoint(original.clone()).unwrap();
    store.save(latest.clone()).unwrap();
    store.close().unwrap();

    let (store, imported, _) = Store::open(&directory.0).unwrap();
    assert_eq!(latest, imported);
    assert_eq!(original, store.rollback().unwrap());
    assert!(store.rollback().is_err());
    store.close().unwrap();

    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(original, restored);
    store.close().unwrap();
}

#[test]
fn rejected_import_preserves_the_last_commit_and_undo_point_even_after_close() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let mut original = fixture();
    original.history.clear();
    original.settings.home = "https://pre-import.invalid/private-home".into();
    let mut first = fixture();
    first.settings.home = "https://first-import.invalid/private-home".into();
    store.commit_import(&original, &first).unwrap();

    let live = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
    live.execute_batch(
        "CREATE TRIGGER reject_undo BEFORE UPDATE ON import_checkpoint BEGIN
             SELECT RAISE(ABORT, json_extract(NEW.payload, '$.settings.home'));
         END;",
    )
    .unwrap();
    let mut rejected = first.clone();
    rejected.session.windows[0].tabs.reverse();
    rejected.settings.home = "https://failed-import.invalid/".into();
    let error = store.commit_import(&first, &rejected).unwrap_err();
    assert!(error.contains("constraint failed"));
    assert!(!error.contains("first-import.invalid"));
    live.execute_batch("DROP TRIGGER reject_undo").unwrap();
    drop(live);
    store.flush().unwrap();
    store.close().unwrap();

    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(restored, first);

    let live = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
    live.execute_batch(
        "CREATE TRIGGER reject_rollback BEFORE DELETE ON import_checkpoint BEGIN
             SELECT RAISE(ABORT, json_extract(OLD.payload, '$.settings.home'));
         END;",
    )
    .unwrap();
    let error = store.rollback().unwrap_err();
    assert!(error.contains("constraint failed"));
    assert!(!error.contains("pre-import.invalid"));
    live.execute_batch("DROP TRIGGER reject_rollback").unwrap();
    drop(live);

    assert_eq!(store.rollback().unwrap(), original);
    assert!(store.rollback().is_err());
    store.close().unwrap();
}

#[test]
fn recovers_from_physical_damage_using_the_last_backup() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    store.save(fixture()).unwrap();
    store.close().unwrap();
    fs::write(directory.0.join(LIVE_FILE), b"unreadable database").unwrap();

    let (restored, state, unclean) = Store::open(&directory.0).unwrap();
    assert!(unclean);
    assert_eq!(state, fixture());
    restored.close().unwrap();
}

#[test]
fn recovery_skips_unreadable_snapshots_and_accepts_partial_v1_settings() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    store.save(fixture()).unwrap();
    store.close().unwrap();
    let conn = Connection::open(directory.0.join(BACKUP_FILE)).unwrap();
    conn.execute_batch(
        r#"UPDATE snapshots SET payload = '{"settings":{"home":"https://home.invalid/"}}';
           INSERT INTO snapshots (payload) VALUES ('{}'), ('{broken'), (CAST(X'FF' AS TEXT)), (X'FF');"#,
    )
    .unwrap();
    drop(conn);
    fs::write(directory.0.join(LIVE_FILE), b"damaged").unwrap();
    let (store, restored, recovered) = Store::open(&directory.0).unwrap();
    assert!(recovered);
    let mut expected = State::default();
    expected.settings.home = "https://home.invalid/".into();
    assert_eq!(restored, expected);
    store.close().unwrap();
}

#[test]
fn failed_recovery_never_commits_repaired_rows_without_a_dirty_marker() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    store.save(fixture()).unwrap();
    store.close().unwrap();
    let live = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
    live.execute_batch(
        "DELETE FROM session_rows;
         CREATE TRIGGER fail_marker BEFORE UPDATE ON run_state BEGIN
            SELECT RAISE(ABORT, 'interrupted during repair');
         END;",
    )
    .unwrap();
    assert!(Store::open(&directory.0).is_err());
    let count: i64 = live
        .query_row("SELECT count(*) FROM session_rows", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
    live.execute_batch("DROP TRIGGER fail_marker").unwrap();
    drop(live);

    let (store, restored, recovered) = Store::open(&directory.0).unwrap();
    assert!(recovered);
    assert_eq!(restored, fixture());
    drop(store);
    let (store, restored, unclean) = Store::open(&directory.0).unwrap();
    assert!(unclean);
    assert_eq!(restored, fixture());
    store.close().unwrap();
}

#[test]
fn invalid_snapshots_cannot_silently_replace_a_profile_with_defaults() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    store.checkpoint(State::default()).unwrap();
    store.save(fixture()).unwrap();
    store.flush().unwrap();
    let live = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
    live.execute("UPDATE import_checkpoint SET payload = '{}'", [])
        .unwrap();
    assert!(store.rollback().is_err());
    let checkpoint: String = live
        .query_row("SELECT payload FROM import_checkpoint", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(checkpoint, "{}");
    drop(live);
    store.close().unwrap();

    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(restored, fixture());
    store.close().unwrap();
    fs::remove_file(directory.0.join(LIVE_FILE)).unwrap();
    let backup = Connection::open(directory.0.join(BACKUP_FILE)).unwrap();
    backup
        .execute("UPDATE snapshots SET payload = '[]'", [])
        .unwrap();
    assert!(Store::open(&directory.0).is_err());
    backup
        .execute(
            "UPDATE snapshots SET payload = ?1",
            [rows::json(&State::default()).unwrap()],
        )
        .unwrap();
    drop(backup);
    let (store, saved, recovered) = Store::open(&directory.0).unwrap();
    assert!(recovered);
    assert_eq!(saved, State::default());
    store.close().unwrap();
}

#[test]
fn clearing_backups_removes_pre_import_and_rotating_snapshots() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    store.save(fixture()).unwrap();
    store.flush().unwrap();
    assert!(directory.0.join(BACKUP_FILE).is_file());
    store.checkpoint(fixture()).unwrap();
    store.save(State::default()).unwrap();
    store.clear_backups().unwrap();
    assert!(store.rollback().is_err());
    store.close().unwrap();
    assert!(!directory.0.join(BACKUP_FILE).exists());

    let (store, after, _) = Store::open(&directory.0).unwrap();
    assert_eq!(after, State::default());
    store.close().unwrap();
}

#[test]
fn a_save_updates_only_changed_session_rows() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let mut state = fixture();
    store.save(state.clone()).unwrap();
    store.flush().unwrap();

    let observer = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
    observer
        .execute_batch(
            "CREATE TABLE write_log (kind INTEGER NOT NULL);
         CREATE TRIGGER record_insert AFTER INSERT ON session_rows BEGIN
             INSERT INTO write_log VALUES (new.kind);
         END;
         CREATE TRIGGER record_update AFTER UPDATE ON session_rows BEGIN
             INSERT INTO write_log VALUES (new.kind);
         END;
         CREATE TRIGGER record_delete AFTER DELETE ON session_rows BEGIN
             INSERT INTO write_log VALUES (old.kind);
         END;",
        )
        .unwrap();

    state.session.windows[0].tabs[1].title = "One changed title".into();
    store.save(state).unwrap();
    store.flush().unwrap();
    let count: i64 = observer
        .query_row("SELECT count(*) FROM write_log", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
    store.close().unwrap();
}

#[test]
fn snapshots_remove_url_credentials_and_associated_titles() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let mut state = fixture();
    state.session.windows[0].tabs[0].url = "https://site.invalid/callback?%63ode=unsafe-marker&state=unsafe-marker&keep=%2f&flag&keep=+#section".into();
    state.session.windows[0].tabs[0].title = "Page echoing unsafe-marker".into();
    state.session.windows[0].tabs[1].url =
        "https://site.invalid/reading?state=NY&q=a+b#footnote".into();
    state.session.windows[0].tabs[1].title = "Ordinary page".into();
    state.session.closed[0].url = "https://unsafe-marker:unsafe-marker@site.invalid/docs".into();
    state.session.closed[0].title = "Page echoing unsafe-marker".into();
    state.session.closed_windows[0].tabs[0].url =
        "https://site.invalid/#/callback?Access-Token=unsafe-marker&tab=2".into();
    state.session.closed_windows[0].tabs[0].title = "Page echoing unsafe-marker".into();
    state.bookmarks[0].url = "https://site.invalid/download?X-Amz-Signature=unsafe-marker".into();
    state.bookmarks[0].title = "Page echoing unsafe-marker".into();
    state.history[0].url = "https://site.invalid/?next=https%3A%2F%2Fsite.invalid%2F%3Fid_token%3Dunsafe-marker&ref=docs".into();
    state.history[0].title = "Page echoing unsafe-marker".into();
    state.settings.home = "https://site.invalid/?token=unsafe-marker#intro".into();
    let live = state.clone();

    store.save(state.clone()).unwrap();
    store.close().unwrap();
    assert_eq!(state, live);

    for file in [LIVE_FILE, BACKUP_FILE] {
        let bytes = fs::read(directory.0.join(file)).unwrap();
        let marker = b"unsafe-marker";
        assert!(!bytes.windows(marker.len()).any(|window| window == marker));
    }
    let (store, saved, _) = Store::open(&directory.0).unwrap();
    let tabs = &saved.session.windows[0].tabs;
    assert_eq!(
        tabs[0].url,
        "https://site.invalid/callback?keep=%2f&flag&keep=+#section"
    );
    assert!(tabs[0].title.is_empty());
    assert_eq!(tabs[1], live.session.windows[0].tabs[1]);
    assert_eq!(saved.session.closed[0].url, "https://site.invalid/docs");
    assert!(saved.session.closed[0].title.is_empty());
    assert_eq!(
        saved.session.closed_windows[0].tabs[0].url,
        "https://site.invalid/"
    );
    assert!(saved.session.closed_windows[0].tabs[0].title.is_empty());
    assert_eq!(saved.bookmarks[0].url, "https://site.invalid/download");
    assert!(saved.bookmarks[0].title.is_empty());
    assert_eq!(saved.history[0].url, "https://site.invalid/?ref=docs");
    assert!(saved.history[0].title.is_empty());
    assert_eq!(saved.settings.home, "https://site.invalid/#intro");
    store.close().unwrap();
}

#[test]
fn import_checkpoint_cannot_restore_url_credentials() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let mut state = fixture();
    state.session.windows[0].tabs[0].url =
        "https://site.invalid/?refresh_token=checkpoint-marker".into();
    state.session.windows[0].tabs[0].title = "Page echoing checkpoint-marker".into();
    store.checkpoint(state).unwrap();

    let bytes = fs::read(directory.0.join(LIVE_FILE)).unwrap();
    let marker = b"checkpoint-marker";
    assert!(!bytes.windows(marker.len()).any(|window| window == marker));
    store.save(State::default()).unwrap();
    store.flush().unwrap();
    let restored = store.rollback().unwrap();
    assert_eq!(
        restored.session.windows[0].tabs[0].url,
        "https://site.invalid/"
    );
    assert!(restored.session.windows[0].tabs[0].title.is_empty());
    store.close().unwrap();
}

fn legacy_credential_snapshot() -> (State, State) {
    let mut expected = fixture();
    expected.session.windows[0].tabs[0].title.clear();
    let mut legacy = expected.clone();
    // Older builds kept a stale title after navigation reached a safe URL.
    legacy.session.windows[0].tabs[0].title =
        "https://example.invalid/callback?token=legacy-marker".into();
    (legacy, expected)
}

#[test]
fn legacy_import_undo_redacts_before_returning_and_writing_a_backup() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    store.checkpoint(State::default()).unwrap();
    let (legacy, expected) = legacy_credential_snapshot();
    let live = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
    live.execute(
        "UPDATE import_checkpoint SET payload = ?1",
        [rows::json(&legacy).unwrap()],
    )
    .unwrap();
    drop(live);

    assert_eq!(store.rollback().unwrap(), expected);
    store.close().unwrap();
    for file in [LIVE_FILE, BACKUP_FILE] {
        let bytes = fs::read(directory.0.join(file)).unwrap();
        let marker = b"legacy-marker";
        assert!(!bytes.windows(marker.len()).any(|window| window == marker));
    }
}

#[test]
fn legacy_backup_recovery_redacts_without_rewriting_the_source_backup() {
    let directory = Directory::new();
    let live_path = directory.0.join(LIVE_FILE);
    let backup_path = directory.0.join(BACKUP_FILE);
    let (store, _, _) = Store::open(&directory.0).unwrap();
    store.save(fixture()).unwrap();
    store.close().unwrap();
    let (legacy, expected) = legacy_credential_snapshot();
    let backup = Connection::open(&backup_path).unwrap();
    let original_payload = rows::json(&legacy).unwrap();
    backup
        .execute("UPDATE snapshots SET payload = ?1", [&original_payload])
        .unwrap();
    drop(backup);
    fs::remove_file(&live_path).unwrap();

    let (store, restored, recovered) = Store::open(&directory.0).unwrap();
    assert!(recovered);
    assert_eq!(restored, expected);
    store.close().unwrap();
    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(restored, expected);
    store.close().unwrap();

    let backup = Connection::open(&backup_path).unwrap();
    let payload: String = backup
        .query_row("SELECT payload FROM snapshots", [], |row| row.get(0))
        .unwrap();
    assert_eq!(payload, original_payload);
}

#[test]
fn failed_background_commit_can_be_reported_and_retried_after_failed_close() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let observer = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
    observer
        .execute_batch(
            "CREATE TRIGGER block_write BEFORE INSERT ON session_rows BEGIN
                 SELECT RAISE(ABORT, 'test blocks session writes');
             END;",
        )
        .unwrap();

    let expected = fixture();
    store.save(expected.clone()).unwrap();
    let failure = store.flush().unwrap_err();
    assert!(failure.contains("constraint failed"));
    assert!(!failure.contains("test blocks session writes"));
    assert_eq!(store.take_error().as_deref(), Some(failure.as_str()));
    assert!(store.take_error().is_none());
    assert_eq!(store.close().unwrap_err(), failure);
    assert!(Store::open(&directory.0).is_err());

    observer.execute_batch("DROP TRIGGER block_write").unwrap();
    drop(observer);
    store.close().unwrap();

    let (store, saved, unclean) = Store::open(&directory.0).unwrap();
    assert_eq!(saved, expected);
    assert!(!unclean);
    store.close().unwrap();
}

#[test]
fn failed_background_backup_can_be_reported_and_retried_by_flush() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let backup = directory.0.join(BACKUP_FILE);
    fs::create_dir(&backup).unwrap();

    let expected = fixture();
    store.save(expected.clone()).unwrap();
    let failure = store.flush().unwrap_err();
    assert_eq!(store.take_error().as_deref(), Some(failure.as_str()));
    assert!(store.take_error().is_none());
    assert!(store.flush().is_err());
    assert!(store.take_error().is_none());

    fs::remove_dir(&backup).unwrap();
    store.flush().unwrap();
    assert!(backup.is_file());
    store.close().unwrap();

    let (store, saved, unclean) = Store::open(&directory.0).unwrap();
    assert_eq!(saved, expected);
    assert!(!unclean);
    store.close().unwrap();
}

#[test]
fn page_boundaries_and_reordered_windows_survive_live_and_backup_restore() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let mut state = fixture();
    let link = state.history[0].clone();
    let tab = state.session.windows[0].tabs[0].clone();
    for size in [193, 128, 65, 64, 0, 130] {
        state.history.resize(size, link.clone());
        state.bookmarks.resize(size, link.clone());
        state.session.closed.resize(size, tab.clone());
        state.session.windows[0].tabs.resize(size, tab.clone());
        state.session.windows.reverse();
        store.save_ref(&state).unwrap();
        store.flush().unwrap();
    }
    state.session.windows.remove(0);
    state.session.closed_windows.clear();
    state.bookmark_folders.clear();
    state.session.windows[0].groups.clear();
    store.save_ref(&state).unwrap();
    store.close().unwrap();

    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(restored, state);
    store.close().unwrap();
    fs::write(directory.0.join(LIVE_FILE), b"damaged").unwrap();
    let (store, backup, recovered) = Store::open(&directory.0).unwrap();
    assert!(recovered);
    assert_eq!(backup, state);
    store.close().unwrap();
}

#[test]
fn failed_delta_is_atomic_and_a_later_snapshot_can_revert_its_edits() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let mut original = fixture();
    original.history.resize(130, original.history[0].clone());
    store.save_ref(&original).unwrap();
    store.flush().unwrap();
    let observer = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
    observer
        .execute_batch(
            "CREATE TRIGGER fail_delta BEFORE UPDATE ON session_rows WHEN new.kind = 11 BEGIN
            SELECT RAISE(ABORT, 'fail history');
        END;",
        )
        .unwrap();
    let mut rejected = original.clone();
    rejected.history.truncate(64);
    rejected.history[0].title = "rejected".into();
    rejected.bookmarks.clear();
    rejected.session.windows[0].tabs[0].title = "rejected".into();
    store.save_ref(&rejected).unwrap();
    let failure = store.flush().unwrap_err();
    assert!(failure.contains("constraint failed"));
    assert!(!failure.contains("fail history"));
    let count: i64 = observer
        .query_row(
            "SELECT count(*) FROM session_rows WHERE kind=11",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 130);
    let bookmarks: i64 = observer
        .query_row(
            "SELECT count(*) FROM session_rows WHERE kind=10",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(bookmarks, original.bookmarks.len() as i64);
    let old: String = observer
        .query_row(
            "SELECT payload FROM session_rows WHERE kind=4 AND owner=0 AND position=0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        rows::parse::<Tab>(&old).unwrap(),
        original.session.windows[0].tabs[0]
    );
    observer.execute_batch("DROP TRIGGER fail_delta").unwrap();
    drop(observer);
    original.history[129].title = "latest".into();
    store.save_ref(&original).unwrap();
    store.close().unwrap();
    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(restored, original);
    store.close().unwrap();
}

#[test]
fn queued_snapshot_is_complete_even_when_its_base_is_outdated() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    let mut state = fixture();
    state.history.resize(180, state.history[0].clone());
    store.save_ref(&state).unwrap();
    store.flush().unwrap();
    let mut latest = state.clone();
    latest.history[135].title = "latest".into();
    let queued = store.capture(&latest).unwrap();
    state.history[0].title = "intermediate".into();
    state.session.windows.clear();
    store.save_ref(&state).unwrap();
    store.flush().unwrap();
    store
        .dispatch
        .lock()
        .unwrap()
        .sender
        .as_ref()
        .unwrap()
        .send(Command::Save(Arc::new(Mutex::new(Some(queued)))))
        .unwrap();
    store.close().unwrap();
    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(restored, latest);
    store.close().unwrap();
}

#[test]
fn loaded_pages_are_checked_for_credentials_before_reuse() {
    let directory = Directory::new();
    let (store, _, _) = Store::open(&directory.0).unwrap();
    store.save(fixture()).unwrap();
    store.close().unwrap();
    let mut link = fixture().history.remove(0);
    link.url = "https://site.invalid/?token=legacy-secret".into();
    link.title = "legacy-secret".into();
    let conn = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
    conn.execute(
        "UPDATE session_rows SET payload = ?1 WHERE kind=11",
        [rows::json(&link).unwrap()],
    )
    .unwrap();
    drop(conn);

    let (store, state, _) = Store::open(&directory.0).unwrap();
    assert_eq!(state.history[0], link);
    store.save_ref(&state).unwrap();
    store.close().unwrap();
    assert_eq!(state.history[0], link);
    let (store, restored, _) = Store::open(&directory.0).unwrap();
    assert_eq!(restored.history[0].url, "https://site.invalid/");
    assert!(restored.history[0].title.is_empty());
    store.close().unwrap();
}

#[test]
fn incomplete_or_out_of_order_rows_recover_from_backup() {
    for damage in [
        "DELETE FROM session_rows WHERE kind IN (1,2)",
        "DELETE FROM session_rows WHERE kind > 0",
        "UPDATE session_rows SET position=2 WHERE kind=11 AND position=0",
        "UPDATE session_rows SET position='invalid' WHERE kind=11 AND position=0",
    ] {
        let directory = Directory::new();
        let (store, _, _) = Store::open(&directory.0).unwrap();
        store.save(fixture()).unwrap();
        store.close().unwrap();
        let conn = Connection::open(directory.0.join(LIVE_FILE)).unwrap();
        conn.execute(damage, []).unwrap();
        drop(conn);
        let (store, restored, recovered) = Store::open(&directory.0).unwrap();
        assert!(recovered);
        assert_eq!(restored, fixture());
        store.close().unwrap();
    }
}

#[test]
fn damaged_history_preserves_newer_bookmarks_and_checkpoint_before_restoring_backup() {
    for damage in [
        "UPDATE session_rows SET payload = CAST(X'FF' AS TEXT) WHERE kind = 11",
        "UPDATE session_rows SET payload = X'FF' WHERE kind = 11",
        "UPDATE session_rows SET payload = '{broken' WHERE kind = 11",
    ] {
        let directory = Directory::new();
        let live = directory.0.join(LIVE_FILE);
        let quarantined = directory.0.join(database::DAMAGED_FILE);
        let (store, _, _) = Store::open(&directory.0).unwrap();
        let backup = fixture();
        store.save_ref(&backup).unwrap();
        store.flush().unwrap();
        let mut newer = backup.clone();
        let bookmark = Link {
            url: "https://unique.invalid/after-backup".into(),
            title: "Only in the newer live database".into(),
            ..Default::default()
        };
        newer.bookmarks.push(bookmark.clone());
        store.checkpoint(newer.clone()).unwrap();
        // Simulate interruption before the next rotating backup.
        drop(store);

        let conn = Connection::open(&live).unwrap();
        assert_eq!(conn.execute(damage, []).unwrap(), 1);
        drop(conn);
        let original = fs::read(&live).unwrap();

        let (store, restored, recovered) = Store::open(&directory.0).unwrap();
        assert!(recovered);
        assert_eq!(restored, backup);
        assert!(fs::read(&quarantined).unwrap() == original);
        let conn = Connection::open(&quarantined).unwrap();
        let payload: String = conn
            .query_row(
                "SELECT payload FROM session_rows WHERE kind=10 AND position=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows::parse::<Link>(&payload).unwrap(), bookmark);
        let payload: String = conn
            .query_row(
                "SELECT payload FROM import_checkpoint WHERE id=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows::parse::<State>(&payload).unwrap(), newer);
        drop(conn);
        store.clear_backups().unwrap();
        assert!(!quarantined.exists());
        store.close().unwrap();
    }
}

#[test]
fn future_schema_with_a_valid_backup_is_left_untouched() {
    let directory = Directory::new();
    let live = directory.0.join(LIVE_FILE);
    let (store, _, _) = Store::open(&directory.0).unwrap();
    store.save(fixture()).unwrap();
    store.close().unwrap();
    assert!(directory.0.join(BACKUP_FILE).is_file());
    let conn = Connection::open(&live).unwrap();
    conn.execute_batch(
        "PRAGMA user_version = 2; UPDATE session_rows SET payload = X'FF' WHERE kind = 11;",
    )
    .unwrap();
    drop(conn);
    let original = fs::read(&live).unwrap();

    let Err(error) = Store::open(&directory.0) else {
        panic!("A newer schema must never be replaced by a backup");
    };
    assert!(error.contains("Unsupported session database schema version 2"));
    assert!(fs::read(&live).unwrap() == original);
    assert!(!directory.0.join(database::DAMAGED_FILE).exists());
}
