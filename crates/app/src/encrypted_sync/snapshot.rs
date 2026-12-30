use age::secrecy::SecretString;
use model::navigation::{allowed_in_https_only, credentials::sensitive_title, storable_url};
use model::{Link, PageTheme, Settings, State, Tab};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

const VERSION: u32 = 1;
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;
const MAX_FILE: u64 = MAX_PAYLOAD as u64 + 64 * 1024;
const MAX_RECORDS: usize = 20_000;
const MAX_URL_BYTES: usize = 8192;
const MAX_LABEL_BYTES: usize = 4096;
const MAX_FOLDER_DEPTH: usize = 64;
// Use age's fallback work factor on every device and cap incoming work to it.
const SCRYPT_WORK_FACTOR: u8 = 18;
const TOO_LARGE: &str = "This Astra snapshot exceeds the supported size.";
const CANNOT_DECRYPT: &str = "Astra could not decrypt this snapshot. Check the passphrase and try again after the file finishes syncing.";
const FILE_EXISTS: &str = "A file with that name already exists. Choose a new filename.";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    version: u32,
    appearance: Appearance,
    bookmarks: Vec<Bookmark>,
    folders: Vec<String>,
    tabs: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Bookmark {
    url: String,
    title: String,
    folder: String,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Appearance {
    theme: String,
    page_theme: PageTheme,
    new_tab_background: String,
    accent: u32,
    vertical: bool,
    collapsed: bool,
    compact: bool,
}

impl Appearance {
    fn capture(settings: &Settings) -> Self {
        let theme = match settings.theme.to_ascii_lowercase().as_str() {
            "light" => "light",
            "dark" => "dark",
            _ => "system",
        };
        let new_tab_background = match settings.new_tab_background.as_str() {
            "night" => "night",
            "dawn" => "dawn",
            "plain" => "plain",
            _ => "auto",
        };
        Self {
            theme: theme.into(),
            page_theme: settings.page_theme,
            new_tab_background: new_tab_background.into(),
            accent: settings.accent & 0x00ff_ffff,
            vertical: settings.vertical,
            collapsed: settings.collapsed,
            compact: settings.compact,
        }
    }

    fn valid(&self) -> bool {
        matches!(self.theme.as_str(), "system" | "light" | "dark")
            && matches!(
                self.new_tab_background.as_str(),
                "auto" | "night" | "dawn" | "plain"
            )
            && self.accent <= 0x00ff_ffff
    }
}

#[derive(Default)]
pub(super) struct Additions {
    pub bookmarks: usize,
    pub folders: usize,
    pub tabs: usize,
}

impl Additions {
    pub fn has_items(&self) -> bool {
        self.bookmarks != 0 || self.folders != 0 || self.tabs != 0
    }
}

impl Snapshot {
    pub(super) fn capture(state: &State) -> Result<Self, String> {
        let mut snapshot = Self {
            version: VERSION,
            appearance: Appearance::capture(&state.settings),
            bookmarks: state
                .bookmarks
                .iter()
                .take(MAX_RECORDS + 1)
                .map(|link| Bookmark {
                    url: link.url.clone(),
                    title: link.title.clone(),
                    folder: link.folder.clone(),
                })
                .collect(),
            folders: state
                .bookmark_folders
                .iter()
                .take(MAX_RECORDS + 1)
                .cloned()
                .collect(),
            tabs: state
                .session
                .windows
                .iter()
                .flat_map(|window| &window.tabs)
                .take(MAX_RECORDS + 1)
                .map(|tab| tab.url.clone())
                .collect(),
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    pub(super) fn save(&self, path: &Path, passphrase: SecretString) -> Result<(), String> {
        if path
            .try_exists()
            .map_err(|error| format!("Could not check the snapshot destination ({error})."))?
        {
            return Err(FILE_EXISTS.into());
        }
        let parent = path.parent().ok_or("Choose a folder for this snapshot.")?;
        let mut file = tempfile::Builder::new()
            .prefix(".astra-sync-")
            .suffix(".tmp")
            .tempfile_in(parent)
            .map_err(|error| format!("Could not create the encrypted snapshot ({error})."))?;
        let mut recipient = age::scrypt::Recipient::new(passphrase);
        recipient.set_work_factor(SCRYPT_WORK_FACTOR);
        let encryptor =
            age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
                .map_err(|_| "Astra could not prepare the snapshot for encryption.".to_owned())?;
        let mut writer = encryptor
            .wrap_output(file.as_file_mut())
            .map_err(|_| "Astra could not start encrypting the snapshot.".to_owned())?;
        let mut bounded = BoundedWriter {
            remaining: MAX_PAYLOAD,
            inner: &mut writer,
        };
        serde_json::to_writer(&mut bounded, self).map_err(|_| {
            if bounded.remaining == 0 {
                TOO_LARGE.to_owned()
            } else {
                "Astra could not write the encrypted snapshot.".to_owned()
            }
        })?;
        writer
            .finish()
            .and_then(|file| file.sync_all())
            .map_err(|error| format!("Could not finish the encrypted snapshot ({error})."))?;
        file.persist_noclobber(path).map_err(|error| {
            if error.error.kind() == io::ErrorKind::AlreadyExists {
                FILE_EXISTS.to_owned()
            } else {
                format!("Could not save the encrypted snapshot ({}).", error.error)
            }
        })?;
        Ok(())
    }

    pub(super) fn open(path: &Path, passphrase: SecretString) -> Result<Self, String> {
        let file =
            File::open(path).map_err(|error| format!("Could not open the snapshot ({error})."))?;
        let metadata = file
            .metadata()
            .map_err(|_| "Could not read the snapshot file size.")?;
        if !metadata.is_file() || metadata.len() > MAX_FILE {
            return Err(TOO_LARGE.into());
        }
        let reader = BufReader::new(file.take(MAX_FILE + 1));
        let decryptor = age::Decryptor::new_buffered(reader).map_err(|_| CANNOT_DECRYPT)?;
        if !decryptor.is_scrypt() {
            return Err("Choose a passphrase-encrypted Astra snapshot.".into());
        }
        let mut identity = age::scrypt::Identity::new(passphrase);
        identity.set_max_work_factor(SCRYPT_WORK_FACTOR);
        let reader = decryptor
            .decrypt(std::iter::once(&identity as &dyn age::Identity))
            .map_err(|_| CANNOT_DECRYPT)?;
        let mut payload = Vec::new();
        reader
            .take(MAX_PAYLOAD as u64 + 1)
            .read_to_end(&mut payload)
            .map_err(|_| CANNOT_DECRYPT)?;
        if payload.len() > MAX_PAYLOAD {
            return Err(TOO_LARGE.into());
        }
        let mut snapshot: Self =
            serde_json::from_slice(&payload).map_err(|_| "Choose a supported Astra snapshot.")?;
        snapshot.validate()?;
        Ok(snapshot)
    }

    fn validate(&mut self) -> Result<(), String> {
        if self.version != VERSION || !self.appearance.valid() {
            return Err("Choose a supported Astra snapshot.".into());
        }
        if [self.bookmarks.len(), self.folders.len(), self.tabs.len()]
            .into_iter()
            .any(|count| count > MAX_RECORDS)
        {
            return Err(TOO_LARGE.into());
        }
        self.folders
            .retain(|folder| !folder.is_empty() && valid_folder(folder));
        self.bookmarks.retain_mut(|bookmark| {
            if !normalize_url(&mut bookmark.url) || !valid_folder(&bookmark.folder) {
                return false;
            }
            if !valid_label(&bookmark.title) || sensitive_title(&bookmark.title) {
                bookmark.title.clear();
            }
            true
        });
        self.tabs.retain_mut(normalize_url);
        Ok(())
    }

    pub(super) fn preview(&self, state: &State, wid: u64) -> (State, Additions) {
        let mut next = state.clone();
        let mut additions = Additions::default();
        let mut folders: HashSet<_> = state
            .bookmark_folders
            .iter()
            .map(String::as_str)
            .chain(state.bookmarks.iter().map(|link| link.folder.as_str()))
            .collect();
        for folder in &self.folders {
            if folders.insert(folder) {
                next.bookmark_folders.push(folder.clone());
                additions.folders += 1;
            }
        }

        let mut bookmarks: HashSet<_> = state
            .bookmarks
            .iter()
            .map(|link| (link.url.as_str(), link.folder.as_str()))
            .collect();
        for bookmark in &self.bookmarks {
            if bookmarks.insert((&bookmark.url, &bookmark.folder)) {
                next.bookmarks.push(Link {
                    url: bookmark.url.clone(),
                    title: bookmark.title.clone(),
                    folder: bookmark.folder.clone(),
                    ..Link::default()
                });
                additions.bookmarks += 1;
            }
        }

        if state
            .session
            .window(wid)
            .is_some_and(|window| window.active != 0)
        {
            let mut tabs: HashSet<_> = state
                .session
                .windows
                .iter()
                .flat_map(|window| &window.tabs)
                .map(|tab| tab.url.as_str())
                .collect();
            let incoming: Vec<_> = self
                .tabs
                .iter()
                .map(String::as_str)
                .filter(|url| {
                    (!state.settings.https_only || allowed_in_https_only(url)) && tabs.insert(*url)
                })
                .collect();
            let ids = next.session.alloc_many(incoming.len());
            if let Some(window) = next.session.window_mut(wid) {
                let workspace = &window.workspace;
                additions.tabs = incoming.len();
                window
                    .tabs
                    .extend(incoming.into_iter().zip(ids).map(|(url, id)| Tab {
                        id,
                        url: url.to_owned(),
                        workspace: workspace.clone(),
                        sleeping: true,
                        discarded: true,
                        ..Tab::default()
                    }));
            }
        }
        (next, additions)
    }

    pub(super) fn appearance_differs(&self, settings: &Settings) -> bool {
        self.appearance != Appearance::capture(settings)
    }

    pub(super) fn apply_appearance(&self, settings: &mut Settings) {
        settings.theme.clone_from(&self.appearance.theme);
        settings.page_theme = self.appearance.page_theme;
        settings
            .new_tab_background
            .clone_from(&self.appearance.new_tab_background);
        settings.accent = self.appearance.accent;
        settings.vertical = self.appearance.vertical;
        settings.collapsed = self.appearance.collapsed;
        settings.compact = self.appearance.compact;
    }
}

fn normalize_url(url: &mut String) -> bool {
    if url.len() > MAX_URL_BYTES {
        return false;
    }
    let Some(parsed) = storable_url(url) else {
        return false;
    };
    if parsed.as_str() != url.as_str() {
        *url = parsed.into();
    }
    true
}

fn valid_folder(folder: &str) -> bool {
    valid_label(folder)
        && !sensitive_title(folder)
        && crate::import_adapter::bookmark_path(folder).len() <= MAX_FOLDER_DEPTH
}

fn valid_label(label: &str) -> bool {
    label.len() <= MAX_LABEL_BYTES
        && !label.chars().any(|c| {
            c.is_control()
                || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

struct BoundedWriter<W> {
    inner: W,
    remaining: usize,
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self
            .inner
            .write(&bytes[..bytes.len().min(self.remaining)])?;
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(url: &str, folder: &str) -> Link {
        Link {
            url: url.into(),
            title: "Saved article".into(),
            folder: folder.into(),
            ..Link::default()
        }
    }

    #[test]
    fn snapshot_captures_only_supported_records() {
        let mut source = State::default();
        source.settings.profile_label = "personal-profile-marker".into();
        source.settings.home = "https://start-page.test/".into();
        source
            .history
            .push(link("https://history-marker.test/", ""));
        source.inventory.push("extension-marker".into());
        source
            .bookmarks
            .push(link("https://bookmark.test/article", "Articles"));
        source.bookmarks.push(link(
            "https://bookmark.test/?access_token=credential-marker",
            "",
        ));
        source.bookmark_folders.push("Empty folder".into());
        let wid = source.session.new_window("https://open-tab.test/".into());
        source
            .session
            .new_tab(wid, "file:///C:/local-marker".into(), false);
        source.session.new_tab(
            wid,
            "https://open-tab.test/#access_token=credential-marker".into(),
            false,
        );
        source.session.closed.push(Tab {
            url: "https://closed-tab.test/".into(),
            ..Tab::default()
        });

        let snapshot = Snapshot::capture(&source).unwrap();
        assert_eq!(snapshot.bookmarks.len(), 1);
        assert_eq!(snapshot.folders, ["Empty folder"]);
        assert_eq!(snapshot.tabs, ["https://open-tab.test/"]);
        let json = serde_json::to_string(&snapshot).unwrap();
        for excluded in [
            "personal-profile",
            "start-page",
            "history-marker",
            "extension-marker",
            "local-marker",
            "credential-marker",
            "closed-tab",
        ] {
            assert!(!json.contains(excluded));
        }
    }

    #[test]
    fn preview_is_additive_idempotent_and_preserves_navigation_policy() {
        let mut source = State::default();
        source.settings.theme = "dark".into();
        source
            .bookmarks
            .push(link("https://bookmark.test/", "Shared"));
        source
            .bookmarks
            .push(link("https://bookmark.test/", "Other"));
        source.bookmark_folders.push("Empty folder".into());
        let wid = source.session.new_window("https://new-tab.test/".into());
        source
            .session
            .new_tab(wid, "http://unencrypted.test/".into(), false);
        source
            .session
            .new_tab(wid, "https://existing-tab.test/".into(), false);
        let snapshot = Snapshot::capture(&source).unwrap();

        let mut destination = State::default();
        destination.settings.https_only = true;
        destination.settings.extensions = true;
        destination
            .bookmarks
            .push(link("https://bookmark.test/", "Shared"));
        let wid = destination
            .session
            .new_window("https://keep-active.test/".into());
        destination
            .session
            .new_window("https://existing-tab.test/".into());
        let active = destination.session.window(wid).unwrap().active;

        let (mut next, additions) = snapshot.preview(&destination, wid);
        assert_eq!(
            (additions.bookmarks, additions.folders, additions.tabs),
            (1, 1, 1)
        );
        assert_eq!(next.bookmarks[0], destination.bookmarks[0]);
        assert_eq!(next.settings, destination.settings);
        let window = next.session.window(wid).unwrap();
        assert_eq!(window.active, active);
        assert!(window.tabs[1].sleeping && window.tabs[1].discarded);
        assert_eq!(window.tabs[1].url, "https://new-tab.test/");
        assert!(snapshot.appearance_differs(&next.settings));
        snapshot.apply_appearance(&mut next.settings);
        assert_eq!(next.settings.theme, "dark");
        assert!(next.settings.https_only && next.settings.extensions);
        assert!(!snapshot.appearance_differs(&next.settings));
        let (repeated, additions) = snapshot.preview(&next, wid);
        assert!(!additions.has_items());
        assert_eq!(repeated, next);
    }
}
