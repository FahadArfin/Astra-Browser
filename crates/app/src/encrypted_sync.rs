//! Explicit transfers through a user-selected file. Cryptography and file I/O
//! run off the UI thread, and the UI alone can approve a decrypted import.
mod snapshot;

use crate::App;
use age::secrecy::{ExposeSecret, SecretString};
use snapshot::Snapshot;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use ui::dialog;
use windows_sys::Win32::Foundation::HWND;

const TITLE: &str = "Encrypted sync";

pub(super) struct Pending {
    window: u64,
    result: Receiver<Result<Outcome, String>>,
}

enum Outcome {
    Saved(PathBuf),
    Ready(Snapshot),
}

impl App {
    pub(super) fn open_encrypted_sync(&mut self, wid: u64, hwnd: HWND) -> Result<(), String> {
        if self.profile.private || self.store.is_none() {
            return Ok(());
        }
        if self.encrypted_sync.is_some() {
            dialog::info(hwnd, TITLE, "Astra is processing an encrypted snapshot.");
            return Ok(());
        }
        let Some(choice) = dialog::choose_with_description(
            hwnd,
            TITLE,
            "Move bookmarks, appearance preferences, and open web tabs between Astra devices. Save a snapshot to a folder you sync between devices, then open that file in Astra on your other device.",
            &[
                "Save encrypted snapshot…".into(),
                "Open encrypted snapshot…".into(),
            ],
        ) else {
            return Ok(());
        };

        if choice == 0 {
            let Some(path) = dialog::save_sync_snapshot(hwnd) else {
                return Ok(());
            };
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("age"))
            {
                dialog::info(hwnd, TITLE, "Use a new filename ending in .age.");
                return Ok(());
            }
            let Some(passphrase) = export_passphrase(hwnd) else {
                return Ok(());
            };
            let snapshot = Snapshot::capture(&self.state)?;
            self.start_encrypted_sync(wid, move || {
                snapshot.save(&path, passphrase)?;
                Ok(Outcome::Saved(path))
            })
        } else {
            let Some(path) = dialog::open_sync_snapshot(hwnd) else {
                return Ok(());
            };
            let Some(passphrase) =
                passphrase(hwnd, "Enter the passphrase used to save this snapshot.")
            else {
                return Ok(());
            };
            self.start_encrypted_sync(wid, move || {
                Snapshot::open(&path, passphrase).map(Outcome::Ready)
            })
        }
    }

    fn start_encrypted_sync(
        &mut self,
        window: u64,
        work: impl FnOnce() -> Result<Outcome, String> + Send + 'static,
    ) -> Result<(), String> {
        let (sender, result) = mpsc::channel();
        std::thread::Builder::new()
            .name("astra-encrypted-sync".into())
            .spawn(move || {
                let _ = sender.send(work());
            })
            .map_err(|_| "Astra could not start encrypted sync.".to_owned())?;
        self.encrypted_sync = Some(Pending { window, result });
        Ok(())
    }

    pub(super) fn poll_encrypted_sync(&mut self) {
        let Some(pending) = &self.encrypted_sync else {
            return;
        };
        let result = match pending.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                Err("Encrypted sync ended before it finished.".into())
            }
        };
        let wid = pending.window;
        self.encrypted_sync = None;
        if self.closing.is_some() || self.restart.is_some() {
            return;
        }
        let Some(hwnd) = self.frames.get(&wid).map(|frame| frame.hwnd) else {
            return;
        };
        match result {
            Ok(Outcome::Saved(path)) => dialog::info(
                hwnd,
                TITLE,
                &format!(
                    "Saved an encrypted snapshot to {}.\n\nOnce the file reaches your other device, open it from Encrypted sync and enter the same passphrase.",
                    path.display()
                ),
            ),
            Ok(Outcome::Ready(snapshot)) => {
                if let Err(error) = self.review_encrypted_sync(wid, hwnd, snapshot) {
                    dialog::info(hwnd, TITLE, &error);
                }
            }
            Err(error) => dialog::info(hwnd, TITLE, &error),
        }
    }

    fn review_encrypted_sync(
        &mut self,
        wid: u64,
        hwnd: HWND,
        snapshot: Snapshot,
    ) -> Result<(), String> {
        let (mut next, additions) = snapshot.preview(&self.state, wid);
        let mut choices = Vec::new();
        if additions.has_items() {
            choices.push("Add bookmarks, folders, and tabs".into());
        }
        if snapshot.appearance_differs(&self.state.settings) {
            let label = if additions.has_items() {
                "Add items and apply appearance preferences"
            } else {
                "Apply appearance preferences"
            };
            choices.push(label.into());
        }
        if choices.is_empty() {
            dialog::info(
                hwnd,
                TITLE,
                "This snapshot has no new items or appearance changes.",
            );
            return Ok(());
        }
        let description = format!(
            "Adds {} bookmarks, {} folders, and {} tabs. New tabs will open in the background. Appearance preferences cover the browser theme, page color mode, accent, start page background, and tab layout.",
            additions.bookmarks, additions.folders, additions.tabs
        );
        let Some(choice) =
            dialog::choose_with_description(hwnd, "Review snapshot", &description, &choices)
        else {
            return Ok(());
        };
        if !additions.has_items() || choice == 1 {
            snapshot.apply_appearance(&mut next.settings);
        }
        let Some(store) = &self.store else {
            return Ok(());
        };
        store.commit_import(&self.state, &next)?;
        self.state.bookmarks = next.bookmarks;
        self.state.bookmark_folders = next.bookmark_folders;
        self.state.session = next.session;
        if self.state.settings != next.settings {
            self.apply_preferences(wid, hwnd, next.settings, None);
        }
        self.sync().map_err(|error| {
            format!(
                "Saved the selected profile changes. Astra could not refresh the window ({error})."
            )
        })?;
        dialog::info(
            hwnd,
            TITLE,
            "Applied the selected changes to this Astra profile.",
        );
        Ok(())
    }
}

fn passphrase(hwnd: HWND, prompt: &str) -> Option<SecretString> {
    dialog::ask_secret(hwnd, TITLE, prompt).map(SecretString::from)
}

fn export_passphrase(hwnd: HWND) -> Option<SecretString> {
    let secret = passphrase(
        hwnd,
        "Create a passphrase of at least 16 characters. Use several randomly chosen words and keep the passphrase for your other device.",
    )?;
    if secret.expose_secret().trim().chars().count() < 16 {
        dialog::info(
            hwnd,
            TITLE,
            "Choose a passphrase with at least 16 characters.",
        );
        return None;
    }
    let repeated = passphrase(hwnd, "Enter the same passphrase again.")?;
    if secret.expose_secret() != repeated.expose_secret() {
        dialog::info(hwnd, TITLE, "The passphrases did not match.");
        return None;
    }
    Some(secret)
}
