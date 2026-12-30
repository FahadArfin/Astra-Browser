mod database;
mod privacy;
mod rows;

use database::{Database, Published};
pub use database::{DownloadSource, ReadingItem, MAX_DOWNLOAD_SOURCES};
use model::State;
use rows::Snapshot;
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};

type Reply<T> = mpsc::Sender<Result<T, String>>;
type Pending = Arc<Mutex<Option<Snapshot>>>;

enum Command {
    Save(Pending),
    Checkpoint(Box<Snapshot>, Option<Box<Snapshot>>, Reply<()>),
    HasImportCheckpoint(Reply<bool>),
    Rollback(Reply<State>),
    Flush(Reply<()>),
    ClearBackups(Reply<()>),
    ReadDownloadSources(Reply<Vec<DownloadSource>>),
    SaveDownloadSources(Vec<DownloadSource>, Reply<()>),
    ClearDownloadSources(Reply<()>),
    ReadReadingList(Reply<Vec<ReadingItem>>),
    SaveReadingItem(String, String, Reply<bool>),
    MarkReadingItem(String, bool, Reply<()>),
    RemoveReadingItem(String, Reply<()>),
    Close(Reply<()>),
}

struct Dispatch {
    sender: Option<mpsc::Sender<Command>>,
    pending: Option<Pending>,
    worker: Option<JoinHandle<()>>,
}

/// Profile-local session persistence. Private windows must keep their state outside this store.
pub struct Store {
    dispatch: Mutex<Dispatch>,
    published: Published,
    errors: Arc<Mutex<Option<String>>>,
}

impl Store {
    /// Loads the profile and marks it open. The flag indicates an unclean exit or backup recovery.
    pub fn open(directory: &Path) -> Result<(Self, State, bool), String> {
        fs::create_dir_all(directory)
            .map_err(|error| format!("Cannot create session directory ({error})"))?;
        let profile_lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("session.lock"))
            .map_err(|error| format!("Cannot open session lock ({error})"))?;
        profile_lock
            .try_lock()
            .map_err(|error| format!("Cannot lock profile session ({error})"))?;

        let (database, state, unclean) = Database::open(directory)?;
        let (sender, receiver) = mpsc::channel();
        let errors = Arc::new(Mutex::new(None));
        let worker_errors = Arc::clone(&errors);
        let published = Arc::clone(&database.published);
        let worker = thread::Builder::new()
            .name("astra-session-store".into())
            .spawn(move || {
                let _profile_lock = profile_lock;
                run(database, receiver, &worker_errors);
            })
            .map_err(|error| format!("Cannot start session writer ({error})"))?;
        let store = Self {
            published,
            dispatch: Mutex::new(Dispatch {
                sender: Some(sender),
                pending: None,
                worker: Some(worker),
            }),
            errors,
        };
        Ok((store, state, unclean))
    }

    /// Queues a state snapshot. The worker redacts URL credentials and coalesces pending saves.
    pub fn save(&self, state: State) -> Result<(), String> {
        self.save_ref(&state)
    }

    fn capture(&self, state: &State) -> Result<Snapshot, String> {
        let previous = self.published.lock().map_err(|_| worker_error())?.upgrade();
        Ok(Snapshot::capture(state, previous.as_deref()))
    }

    /// Capture a complete save while sharing unchanged pages with the committed snapshot.
    /// URL parsing, serialization and disk I/O stay on the worker.
    pub fn save_ref(&self, state: &State) -> Result<(), String> {
        let state = self.capture(state)?;
        let mut dispatch = self.dispatch.lock().map_err(|_| worker_error())?;
        if let Some(pending) = &dispatch.pending {
            let mut slot = pending.lock().map_err(|_| worker_error())?;
            if slot.is_some() {
                *slot = Some(state);
                return Ok(());
            }
        }

        let pending = Arc::new(Mutex::new(Some(state)));
        dispatch
            .sender
            .as_ref()
            .ok_or_else(worker_error)?
            .send(Command::Save(Arc::clone(&pending)))
            .map_err(|_| worker_error())?;
        dispatch.pending = Some(pending);
        Ok(())
    }

    /// Atomically saves a redacted pre-import state and its rollback point.
    pub fn checkpoint(&self, state: State) -> Result<(), String> {
        let snapshot = self.capture(&state)?;
        drop(state);
        self.request(|reply| Command::Checkpoint(Box::new(snapshot), None, reply))
    }

    /// Publish an import and its undo point in the same transaction. A failed
    /// import must never enter the background save queue for a later retry.
    pub fn commit_import(&self, before: &State, after: &State) -> Result<(), String> {
        let before = self.capture(before)?;
        let after = Snapshot::capture(after, Some(&before));
        self.request(|reply| Command::Checkpoint(Box::new(before), Some(Box::new(after)), reply))
    }

    pub fn has_import_checkpoint(&self) -> Result<bool, String> {
        self.request(Command::HasImportCheckpoint)
    }

    /// Restores and consumes the most recent import checkpoint.
    pub fn rollback(&self) -> Result<State, String> {
        self.request(Command::Rollback)
    }

    /// Waits for queued writes and returns any persistence error.
    pub fn flush(&self) -> Result<(), String> {
        self.request(Command::Flush)
    }

    /// Takes the latest unreported error from a background save or backup.
    pub fn take_error(&self) -> Option<String> {
        self.errors
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    /// Removes retained snapshots and the import checkpoint. Save redacted live state first.
    pub fn clear_backups(&self) -> Result<(), String> {
        self.request(Command::ClearBackups)
    }

    pub fn download_sources(&self) -> Result<Vec<DownloadSource>, String> {
        self.request(Command::ReadDownloadSources)
    }

    pub fn remember_download_sources(&self, sources: Vec<DownloadSource>) -> Result<(), String> {
        self.request(|reply| Command::SaveDownloadSources(sources, reply))
    }

    pub fn clear_download_sources(&self) -> Result<(), String> {
        self.request(Command::ClearDownloadSources)
    }

    pub fn reading_list(&self) -> Result<Vec<ReadingItem>, String> {
        self.request(Command::ReadReadingList)
    }

    /// Adds an unread page. Returns false if the address is already saved.
    pub fn save_reading_item(&self, url: &str, title: &str) -> Result<bool, String> {
        self.request(|reply| Command::SaveReadingItem(url.to_owned(), title.to_owned(), reply))
    }

    pub fn mark_reading_item(&self, url: &str, read: bool) -> Result<(), String> {
        self.request(|reply| Command::MarkReadingItem(url.to_owned(), read, reply))
    }

    pub fn remove_reading_item(&self, url: &str) -> Result<(), String> {
        self.request(|reply| Command::RemoveReadingItem(url.to_owned(), reply))
    }

    /// Drains saves, marks a clean exit, and releases the profile lock on success.
    /// A failed close leaves the worker available to retry outstanding writes.
    pub fn close(&self) -> Result<(), String> {
        let mut dispatch = self.dispatch.lock().map_err(|_| worker_error())?;
        let Some(sender) = dispatch.sender.as_ref() else {
            return Ok(());
        };
        let (reply, result) = mpsc::channel();
        sender
            .send(Command::Close(reply))
            .map_err(|_| worker_error())?;
        result.recv().map_err(|_| worker_error())??;
        dispatch.sender.take();
        dispatch.pending = None;
        if let Some(worker) = dispatch.worker.take() {
            worker.join().map_err(|_| worker_error())?;
        }
        Ok(())
    }

    fn request<T>(&self, build: impl FnOnce(Reply<T>) -> Command) -> Result<T, String> {
        let (reply, result) = mpsc::channel();
        {
            let mut dispatch = self.dispatch.lock().map_err(|_| worker_error())?;
            dispatch.pending = None;
            dispatch
                .sender
                .as_ref()
                .ok_or_else(worker_error)?
                .send(build(reply))
                .map_err(|_| worker_error())?;
        }
        result.recv().map_err(|_| worker_error())?
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let dispatch = self
            .dispatch
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        dispatch.sender.take();
        if let Some(worker) = dispatch.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(mut database: Database, receiver: mpsc::Receiver<Command>, errors: &Mutex<Option<String>>) {
    let mut pending = None;
    while let Ok(command) = receiver.recv() {
        match command {
            Command::Save(slot) => {
                let snapshot = slot
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                pending = snapshot.map(|mut state| {
                    state.redact();
                    Arc::new(state)
                });
                if let Err(error) =
                    commit(&mut database, &mut pending).and_then(|()| database.backup(false))
                {
                    *errors.lock().unwrap_or_else(|error| error.into_inner()) = Some(error);
                }
            }
            Command::Checkpoint(mut before, mut after, reply) => {
                before.redact();
                if let Some(snapshot) = &mut after {
                    snapshot.redact();
                }
                let importing = after.is_some();
                let outcome = database.checkpoint(*before, after.map(|snapshot| *snapshot));
                if outcome.is_ok() {
                    pending = None;
                }
                let committed = importing && outcome.is_ok();
                let _ = reply.send(outcome);
                // A separate backup failure cannot undo the committed live rows.
                if committed {
                    if let Err(error) = database.backup(false) {
                        *errors.lock().unwrap_or_else(|error| error.into_inner()) = Some(error);
                    }
                }
            }
            Command::HasImportCheckpoint(reply) => {
                let _ = reply.send(database.has_import_checkpoint());
            }
            Command::Rollback(reply) => {
                let outcome = database.rollback();
                if outcome.is_ok() {
                    pending = None;
                }
                let _ = reply.send(outcome);
            }
            Command::Flush(reply) => {
                let outcome =
                    commit(&mut database, &mut pending).and_then(|()| database.backup(false));
                let _ = reply.send(outcome);
            }
            Command::ClearBackups(reply) => {
                let outcome =
                    commit(&mut database, &mut pending).and_then(|()| database.clear_backups());
                let _ = reply.send(outcome);
            }
            Command::ReadDownloadSources(reply) => {
                let _ = reply.send(database.download_sources());
            }
            Command::SaveDownloadSources(sources, reply) => {
                let _ = reply.send(database.remember_download_sources(sources));
            }
            Command::ClearDownloadSources(reply) => {
                let _ = reply.send(database.clear_download_sources());
            }
            Command::ReadReadingList(reply) => {
                let _ = reply.send(database.reading_list());
            }
            Command::SaveReadingItem(url, title, reply) => {
                let _ = reply.send(database.save_reading_item(&url, &title));
            }
            Command::MarkReadingItem(url, read, reply) => {
                let _ = reply.send(database.mark_reading_item(&url, read));
            }
            Command::RemoveReadingItem(url, reply) => {
                let _ = reply.send(database.remove_reading_item(&url));
            }
            Command::Close(reply) => {
                let outcome = commit(&mut database, &mut pending)
                    .and_then(|()| database.backup(true))
                    .and_then(|()| database.mark_clean());
                let complete = outcome.is_ok();
                let _ = reply.send(outcome);
                if complete {
                    break;
                }
            }
        }
    }
}

fn commit(database: &mut Database, pending: &mut Option<Arc<Snapshot>>) -> Result<(), String> {
    if let Some(state) = pending.as_ref() {
        database.save(state)?;
        *pending = None;
    }
    Ok(())
}

fn worker_error() -> String {
    "Session writer is unavailable".into()
}

#[cfg(test)]
mod tests;
