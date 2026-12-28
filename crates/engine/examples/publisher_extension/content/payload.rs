//! Verify the pinned unpacked files and keep them open for the publisher run.

use std::{
    fmt::Write as _,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

pub(super) fn pin(
    folder: &Path,
    expected: &str,
    max_bytes: usize,
    max_entries: usize,
) -> io::Result<Vec<File>> {
    let mut pins = Vec::new();
    let mut pending = vec![(folder.to_owned(), String::new())];
    let mut digests = Vec::new();
    let mut entries_seen = 0;
    let mut budget = max_bytes;

    while let Some((directory, prefix)) = pending.pop() {
        let handle = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&directory)?;
        let metadata = handle.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other(
                "Package directory must be local and link-free.",
            ));
        }
        pins.push(handle);

        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            entries_seen += 1;
            if entries_seen > max_entries {
                return Err(io::Error::other("Package has too many entries."));
            }
            let name = entry.file_name();
            let name = name
                .to_str()
                .filter(|name| {
                    name.trim() == *name
                        && name.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric()
                                || matches!(byte, b'.' | b'_' | b'-' | b' ')
                        })
                })
                .ok_or_else(|| io::Error::other("Package entry has an unexpected name."))?;
            let relative = format!("{prefix}{name}");
            if entry.file_type()?.is_dir() {
                pending.push((entry.path(), format!("{relative}/")));
                continue;
            }

            let file = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(entry.path())?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return Err(io::Error::other("Package entry must be a regular file."));
            }
            let mut bytes = Vec::new();
            (&file).take(budget as u64 + 1).read_to_end(&mut bytes)?;
            budget = budget
                .checked_sub(bytes.len())
                .ok_or_else(|| io::Error::other("Package exceeds the fixture size limit."))?;
            digests.push((
                relative,
                super::super::sha256(&bytes).map_err(io::Error::other)?,
            ));
            pins.push(file);
        }
    }

    digests.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut listing = String::new();
    for (path, digest) in digests {
        let _ = writeln!(listing, "{digest} {path}");
    }
    let observed = super::super::sha256(listing.as_bytes()).map_err(io::Error::other)?;
    if observed != expected {
        return Err(io::Error::other(
            "Package contents differ from the reviewed publisher payload.",
        ));
    }
    Ok(pins)
}
