//! Expand extension ZIPs into fresh folders owned by the current Astra profile.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};
use zip::read::{ArchiveOffset, Config};
use zip::{CompressionMethod, ZipArchive};

const MIB: u64 = 1024 * 1024;
const MAX_ARCHIVE: u64 = 64 * MIB;
const MAX_FILE: u64 = 32 * MIB;
const MAX_EXPANDED: u64 = 128 * MIB;
const MAX_DIRECTORY: u64 = 4 * MIB;
const MAX_ENTRIES: usize = 4_096;
const MAX_DIRECTORIES: usize = 8_192;
const ZIP_END: &[u8] = b"PK\x05\x06";

pub(super) struct Package {
    root: PathBuf,
    folder: PathBuf,
    keep: bool,
    root_pin: Option<File>,
    _parents: Vec<File>,
}

impl Package {
    pub(super) fn folder(&self) -> &Path {
        &self.folder
    }

    pub(super) fn keep(mut self) {
        self.keep = true;
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        if !self.keep {
            drop(self.root_pin.take());
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

pub(super) fn unpack(source: &Path, profile: &Path) -> Result<Package, String> {
    if !source
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        return Err("Choose a publisher’s .zip extension package.".into());
    }
    if !source.is_absolute() || !local_drive(source) {
        return Err("Choose a ZIP saved on a local drive.".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(source)
        .map_err(archive_error)?;
    let metadata = file.metadata().map_err(archive_error)?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("Choose a regular ZIP file saved on this computer.".into());
    }
    let mut reader = BufReader::new(file);
    let (count, central_start) = preflight(&mut reader, metadata.len())?;
    let config = Config {
        archive_offset: ArchiveOffset::Known(0),
    };
    let mut zip = ZipArchive::with_config(config, reader).map_err(archive_error)?;
    if zip.has_duplicate_names()
        || zip.len() != count
        || zip.central_directory_start() != central_start
        || zip.offset() != 0
    {
        return Err("The ZIP has a duplicate file name or an inconsistent directory.".into());
    }
    zip.validate_header_consistency().map_err(archive_error)?;
    let entries = entries(&zip)?;
    let relative_folder = extension_root(&entries)?;

    let mut package = create_package(profile)?;
    package.folder = package.root.join(relative_folder);
    let mut directories = HashMap::new();
    for (index, entry) in entries.into_iter().enumerate() {
        let mut path = package.root.clone();
        let parents = if entry.directory {
            entry.path.as_path()
        } else {
            entry.path.parent().unwrap_or_else(|| Path::new(""))
        };
        for name in parents.iter() {
            path.push(name);
            if !directories.contains_key(&path) {
                if directories.len() == MAX_DIRECTORIES {
                    return Err("The ZIP has too many folders.".into());
                }
                fs::create_dir(&path).map_err(write_error)?;
                directories.insert(path.clone(), pin_directory(&path)?);
            }
        }
        let mut input = zip.by_index(index).map_err(archive_error)?;
        // Read directory entries too so an invalid size or checksum fails the import.
        let size = input.size();
        let mut limited = (&mut input).take(size + 1);
        let written = if entry.directory {
            io::copy(&mut limited, &mut io::sink())
        } else {
            let mut output =
                File::create_new(package.root.join(entry.path)).map_err(write_error)?;
            io::copy(&mut limited, &mut output)
        }
        .map_err(archive_error)?;
        if written != size {
            return Err("A ZIP entry expanded to a different size than declared.".into());
        }
    }
    Ok(package)
}

fn preflight(reader: &mut (impl Read + Seek), len: u64) -> Result<(usize, u64), String> {
    if len > MAX_ARCHIVE {
        return Err("Extension ZIPs can be up to 64 MiB.".into());
    }
    // Bound archive metadata before the ZIP library allocates its index. ZIP64
    // and split archives are unnecessary within the package size and count limits.
    const END_LEN: usize = 22;
    const ZIP64_LOCATOR_LEN: usize = 20;
    let tail_len = len.min((END_LEN + u16::MAX as usize + ZIP64_LOCATOR_LEN) as u64);
    let mut tail = vec![0; tail_len as usize];
    reader
        .seek(SeekFrom::End(-(tail_len as i64)))
        .map_err(archive_error)?;
    reader.read_exact(&mut tail).map_err(archive_error)?;
    let invalid = || "Choose a complete, single-file extension ZIP.".to_owned();
    let index = tail
        .windows(ZIP_END.len())
        .rposition(|word| word == ZIP_END)
        .ok_or_else(invalid)?;
    let end = tail.get(index..index + END_LEN).ok_or_else(invalid)?;
    let field16 = |i| u16::from_le_bytes([end[i], end[i + 1]]);
    let field32 = |i| {
        u64::from(u32::from_le_bytes([
            end[i],
            end[i + 1],
            end[i + 2],
            end[i + 3],
        ]))
    };
    let count = usize::from(field16(10));
    let size = field32(12);
    let offset = field32(16);
    if field16(4) != 0
        || field16(6) != 0
        || field16(8) != field16(10)
        || offset + size != len - tail_len + index as u64
        || usize::from(field16(20)) != tail.len() - index - END_LEN
        || index
            .checked_sub(ZIP64_LOCATOR_LEN)
            .is_some_and(|locator| tail[locator..].starts_with(b"PK\x06\x07"))
    {
        return Err(invalid());
    }
    if count == 0 || count > MAX_ENTRIES || size > MAX_DIRECTORY || size < count as u64 * 46 {
        return Err("The ZIP is empty or exceeds the extension archive entry limits.".into());
    }
    let mut signature = [0; 4];
    reader
        .seek(SeekFrom::Start(offset))
        .map_err(archive_error)?;
    reader.read_exact(&mut signature).map_err(archive_error)?;
    if signature != *b"PK\x01\x02" {
        return Err(invalid());
    }
    Ok((count, offset))
}

struct Entry {
    path: PathBuf,
    directory: bool,
}

fn entries(zip: &ZipArchive<impl Read + Seek>) -> Result<Vec<Entry>, String> {
    let mut total = 0u64;
    let mut paths = HashSet::new();
    let mut entries = Vec::with_capacity(zip.len());
    for index in 0..zip.len() {
        let entry = zip.by_index_data(index).map_err(archive_error)?;
        if entry.encrypted()
            || !matches!(
                entry.compression(),
                CompressionMethod::Stored | CompressionMethod::Deflated
            )
        {
            return Err("Choose an unencrypted ZIP using standard ZIP compression.".into());
        }
        let directory = entry.is_dir();
        let mode = entry.unix_mode().unwrap_or(0) & 0o170000;
        if entry.is_symlink()
            || entry.external_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || (mode != 0 && mode != if directory { 0o040000 } else { 0o100000 })
        {
            return Err("Extension ZIPs can only contain ordinary files and folders.".into());
        }
        let size = entry.size();
        if (directory && size != 0) || size > MAX_FILE || total + size > MAX_EXPANDED {
            return Err("The ZIP exceeds the unpacked extension size limits.".into());
        }
        total += size;
        let name = entry.name().map_err(archive_error)?;
        let path = safe_path(&name, directory)?;
        let key = path.to_string_lossy().to_uppercase();
        if !paths.insert(key) {
            return Err("Two ZIP entries use the same Windows path.".into());
        }
        entries.push(Entry { path, directory });
    }
    Ok(entries)
}

fn safe_path(name: &str, directory: bool) -> Result<PathBuf, String> {
    let name = if directory {
        name.strip_suffix(['/', '\\']).unwrap_or(name)
    } else {
        name
    };
    let invalid = || "The ZIP contains a path Windows cannot safely unpack.".to_owned();
    if name.encode_utf16().count() > 240 {
        return Err(invalid());
    }
    let mut path = PathBuf::new();
    for (index, part) in name.split(['/', '\\']).enumerate() {
        if index >= 24
            || part.is_empty()
            || part.ends_with([' ', '.'])
            || part
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
            || reserved_device(part)
        {
            return Err(invalid());
        }
        path.push(part);
    }
    Ok(path)
}

fn reserved_device(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn extension_root(entries: &[Entry]) -> Result<&Path, String> {
    if entries
        .iter()
        .any(|entry| !entry.directory && entry.path == Path::new("manifest.json"))
    {
        return Ok(Path::new(""));
    }
    let mut manifests = entries.iter().filter(|entry| {
        !entry.directory
            && entry.path.components().count() == 2
            && entry
                .path
                .file_name()
                .is_some_and(|name| name == "manifest.json")
    });
    let manifest = manifests.next().filter(|_| manifests.next().is_none());
    manifest
        .and_then(|entry| entry.path.parent())
        .ok_or_else(|| {
            "The ZIP needs a manifest.json at its top level or inside one top-level folder.".into()
        })
}

fn pin_directory(path: &Path) -> Result<File, String> {
    let handle = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(write_error)?;
    let meta = handle.metadata().map_err(write_error)?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("Astra’s extension folder must be a regular local folder.".into());
    }
    Ok(handle)
}

fn local_drive(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
}

fn create_package(profile: &Path) -> Result<Package, String> {
    if !profile.is_absolute() || !local_drive(profile) {
        return Err("Astra needs a profile on a local drive to keep extension files.".into());
    }
    let mut parents = Vec::new();
    let ancestors = profile
        .ancestors()
        .filter(|path| path.file_name().is_some())
        .collect::<Vec<_>>();
    for path in ancestors.into_iter().rev() {
        parents.push(pin_directory(path)?);
    }
    let storage = profile.join("extension-packages");
    match fs::create_dir(&storage) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(write_error(error)),
    }
    parents.push(pin_directory(&storage)?);
    let root = unique_folder(&storage)?;
    let mut package = Package {
        folder: root.clone(),
        root,
        keep: false,
        root_pin: None,
        _parents: parents,
    };
    package.root_pin = Some(pin_directory(&package.root)?);
    Ok(package)
}

fn unique_folder(parent: &Path) -> Result<PathBuf, String> {
    let mut random = [0u8; 16];
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            random.as_mut_ptr(),
            random.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err("Windows could not create a unique extension folder.".into());
    }
    let path = parent.join(format!("{:032x}", u128::from_ne_bytes(random)));
    fs::create_dir(&path).map_err(write_error)?;
    Ok(path)
}

fn archive_error(error: impl std::fmt::Display) -> String {
    format!("Could not read the extension ZIP ({error}).")
}

fn write_error(error: io::Error) -> String {
    format!("Could not store the extension in this Astra profile ({error}).")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::{write::SimpleFileOptions, ZipWriter};

    const MANIFEST: &[u8] = br#"{"name":"ZIP fixture","manifest_version":3,"version":"1"}"#;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            Self(unique_folder(&std::env::temp_dir()).unwrap())
        }

        fn zip(&self, entries: &[(&str, &[u8])]) -> PathBuf {
            let path = self.0.join("fixture.zip");
            fs::write(&path, zip_bytes(entries)).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for &(name, contents) in entries {
            archive.start_file(name, options).unwrap();
            archive.write_all(contents).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    #[test]
    fn cancellation_removes_the_copy_and_approval_retains_a_distinct_copy() {
        let fixture = Fixture::new();
        let source = fixture.zip(&[("manifest.json", MANIFEST), ("assets/icon.txt", b"icon")]);
        let canceled = unpack(&source, &fixture.0).unwrap();
        let canceled_path = canceled.folder().to_owned();
        let installed = unpack(&source, &fixture.0).unwrap();
        let installed_path = installed.folder().to_owned();
        assert_ne!(canceled_path, installed_path);
        drop(canceled);
        installed.keep();
        fs::remove_file(source).unwrap();
        assert!(!canceled_path.exists());
        assert_eq!(
            fs::read(installed_path.join("manifest.json")).unwrap(),
            MANIFEST
        );
        assert_eq!(
            fs::read(installed_path.join("assets/icon.txt")).unwrap(),
            b"icon"
        );
    }

    #[test]
    fn accepts_a_wrapper_and_rejects_multiple_wrapped_manifests() {
        let fixture = Fixture::new();
        let source = fixture.zip(&[("build/manifest.json", MANIFEST), ("build/app.js", b"")]);
        let wrapper = unpack(&source, &fixture.0).unwrap();
        assert_eq!(wrapper.folder().file_name().unwrap(), "build");
        assert!(wrapper.folder().join("app.js").is_file());
        drop(wrapper);

        let source = fixture.zip(&[
            ("one/manifest.json", MANIFEST),
            ("two/manifest.json", MANIFEST),
        ]);
        assert!(unpack(&source, &fixture.0).is_err());
    }

    #[test]
    fn refuses_unsafe_names_links_and_windows_aliases() {
        let fixture = Fixture::new();
        for name in [
            "../outside.js",
            "sub/../outside.js",
            "/absolute.js",
            "C:\\disk.js",
            "\\\\host\\share\\file.js",
            "safe.js:hidden",
            "aux.txt",
            "COM¹.txt",
            "file. ",
            "sub//file.js",
            "bad\0name.js",
        ] {
            assert!(safe_path(name, false).is_err(), "{name:?}");
        }
        let source = fixture.zip(&[("manifest.json", MANIFEST), ("MANIFEST.JSON", MANIFEST)]);
        assert!(unpack(&source, &fixture.0).is_err());

        let mut archive = ZipWriter::new(File::create(&source).unwrap());
        let options = SimpleFileOptions::default();
        archive.start_file("manifest.json", options).unwrap();
        archive.write_all(MANIFEST).unwrap();
        archive
            .add_symlink("link.js", "../outside.js", options)
            .unwrap();
        drop(archive.finish().unwrap());
        assert!(unpack(&source, &fixture.0).is_err());
        assert!(!fixture.0.join("extension-packages").exists());
    }

    #[test]
    fn bounds_the_archive_before_opening_its_index() {
        assert!(preflight(&mut Cursor::new([]), MAX_ARCHIVE + 1).is_err());
        let mut bytes = zip_bytes(&[("manifest.json", MANIFEST)]);
        let count = (MAX_ENTRIES as u16 + 1).to_le_bytes();
        let end = bytes.len() - 22;
        bytes[end + 8..end + 10].copy_from_slice(&count);
        bytes[end + 10..end + 12].copy_from_slice(&count);
        let len = bytes.len() as u64;
        assert!(preflight(&mut Cursor::new(bytes), len).is_err());
    }

    #[test]
    fn corrupted_content_removes_the_partially_unpacked_copy() {
        let fixture = Fixture::new();
        let source = fixture.0.join("corrupt.zip");
        let mut bytes = zip_bytes(&[("manifest.json", MANIFEST)]);
        let len = bytes.len() as u64;
        let (_, central) = preflight(&mut Cursor::new(&bytes), len).unwrap();
        let central_crc = central as usize + 16;
        bytes[14] ^= 1;
        bytes[central_crc] ^= 1;
        fs::write(&source, bytes).unwrap();
        assert!(unpack(&source, &fixture.0).is_err());
        assert_eq!(
            fs::read_dir(fixture.0.join("extension-packages"))
                .unwrap()
                .count(),
            0
        );
    }
}
