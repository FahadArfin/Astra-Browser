//! Reopen a local package for each review. During installation, Windows
//! sharing restrictions cover the interval until WebView2 calls back.

use super::{password_manager, summary, Manifest};
use std::fmt::Write;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};

pub(super) struct Review {
    pub pages: super::Pages,
    pub folder: PathBuf,
    pub summary: String,
    _pins: Pins,
}

#[derive(Default)]
pub(super) struct Pins(Vec<File>);

impl Pins {
    pub(super) fn directory(&mut self, dir: &Path) -> Result<(), String> {
        let handle = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)
            .map_err(|error| format!("Open extension folder: {error}"))?;
        let meta = handle.metadata().map_err(|error| error.to_string())?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(
                "Choose a local folder outside links, junctions and cloud placeholders.".into(),
            );
        }
        self.0.push(handle);
        Ok(())
    }

    pub(super) fn read(&mut self, path: &Path) -> Result<Vec<u8>, String> {
        self.read_with_prefix(path, Vec::new())
    }

    fn read_with_prefix(&mut self, path: &Path, mut bytes: Vec<u8>) -> Result<Vec<u8>, String> {
        const MAX_JSON_BYTES: u64 = 1024 * 1024;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|error| error.to_string())?;
        let meta = file.metadata().map_err(|error| error.to_string())?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("Review requires a regular local JSON file without links.".into());
        }
        let prefix_len = bytes.len();
        (&file)
            .take(MAX_JSON_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if (bytes.len() - prefix_len) as u64 > MAX_JSON_BYTES {
            return Err("This JSON file exceeds the 1 MiB review limit.".into());
        }
        self.0.push(file);
        Ok(bytes)
    }
}

pub(super) fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    serde_json::from_slice(bytes).map_err(|error| error.to_string())
}

pub(super) fn open(
    dir: &Path,
    installed_id: Option<&str>,
    shortcut_settings: Option<&model::Settings>,
) -> Result<Review, String> {
    let folder = std::path::absolute(dir).map_err(|error| error.to_string())?;
    let drive = match folder.components().next() {
        Some(Component::Prefix(prefix)) => prefix.kind(),
        _ => return Err("Cannot resolve the extension drive.".into()),
    };
    let Prefix::Disk(letter) = drive else {
        return Err("Select an unpacked extension folder on a local drive.".into());
    };
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // Win32 DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_CDROM, DRIVE_RAMDISK.
    if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5 | 6)
        || folder.file_name().is_none()
        || folder.as_os_str().encode_wide().any(|unit| unit == 0)
    {
        return Err("Select an unpacked extension folder on a local drive.".into());
    }
    // Pin parents first so an intermediate rename cannot redirect the path.
    let mut pins = Pins::default();
    let parents = folder
        .ancestors()
        .filter(|p| p.file_name().is_some())
        .collect::<Vec<_>>();
    if parents.len() > 128 {
        return Err("The extension folder is too deeply nested to review.".into());
    }
    for path in parents.into_iter().rev() {
        pins.directory(path)?;
    }
    // Keep the manifest directly after its path in the fingerprint buffer.
    let prefix: Vec<u8> = folder
        .as_os_str()
        .encode_wide()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    let prefix_len = prefix.len();
    let bytes = pins
        .read_with_prefix(&folder.join("manifest.json"), prefix)
        .map_err(|error| format!("Read manifest.json: {error}"))?;
    let manifest: Manifest =
        parse(&bytes[prefix_len..]).map_err(|error| format!("Read manifest.json: {error}"))?;
    validate(&manifest)?;
    let name = manifest
        .localized_name(&folder, &mut pins)
        .unwrap_or_else(|| manifest.name.clone());
    if name.trim().is_empty() || name.chars().count() > 256 {
        return Err("The extension display name is empty or too long to review.".into());
    }
    let mut summary = summary(&manifest, &name, shortcut_settings);
    if let Some(installed_id) = installed_id {
        password_manager::append_folder_identity(
            manifest.key.as_deref(),
            installed_id,
            &mut summary,
        );
        password_manager::append_folder_pages(&manifest, &folder, &mut summary);
    }
    // A formatted summary alone loses unknown fields, ordering and duplicates.
    // Bind approval to the exact manifest and the selected Windows path.
    let digest = sha256(&bytes).ok_or("Windows could not fingerprint the extension manifest.")?;
    summary.push_str("\n\nFolder path and manifest SHA-256\n");
    for byte in digest {
        let _ = write!(summary, "{byte:02x}");
    }
    summary.push_str("\nThis review does not verify the publisher or the extension’s code.");
    Ok(Review {
        pages: super::Pages::from_manifest(&manifest),
        folder,
        summary,
        _pins: pins,
    })
}

pub(super) fn sha256(input: &[u8]) -> Option<[u8; 32]> {
    let mut digest = [0u8; 32];
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            input.as_ptr(),
            u32::try_from(input.len()).ok()?,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    (status >= 0).then_some(digest)
}

fn validate(manifest: &Manifest) -> Result<(), String> {
    if !matches!(manifest.manifest_version, 2 | 3) {
        return Err("Astra can review only Manifest V2 and V3 declarations.".into());
    }
    let version = &manifest.version;
    if manifest.name.trim().is_empty()
        || version.split('.').count() > 4
        || version.split('.').any(|part| {
            !part.bytes().all(|b| b.is_ascii_digit())
                || part.parse::<u16>().is_err()
                || (part.len() > 1 && part.starts_with('0'))
        })
        || !version.bytes().any(|b| matches!(b, b'1'..=b'9'))
    {
        return Err("manifest.json requires a name and a valid numeric extension version.".into());
    }
    for permission in manifest
        .permissions
        .iter()
        .chain(&manifest.optional_permissions)
    {
        if manifest.manifest_version == 2 && site_pattern(permission) {
            continue;
        }
        if permission.is_empty()
            || !permission
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            || permission.contains("__MSG_")
        {
            return Err("Invalid API permission. Manifest V3 site patterns belong in host_permissions or optional_host_permissions.".into());
        }
    }
    check_sites(&manifest.host_permissions)?;
    check_sites(&manifest.optional_host_permissions)?;
    for rule in &manifest.content_scripts {
        if rule.matches.is_empty() || (rule.js.is_empty() && rule.css.is_empty()) {
            return Err(
                "Each content script needs site matches and script or stylesheet files.".into(),
            );
        }
        check_sites(&rule.matches)?;
        check_sites(&rule.exclude_matches)?;
        if rule
            .include_globs
            .iter()
            .chain(&rule.exclude_globs)
            .any(|glob| {
                glob.is_empty() || glob.contains("__MSG_") || glob.chars().any(char::is_control)
            })
        {
            return Err("Content script filters must use explicit nonempty patterns.".into());
        }
    }
    if let Some(external) = &manifest.externally_connectable {
        check_sites(&external.matches)?;
        if external.ids.iter().any(|id| {
            id != "*" && (id.len() != 32 || !id.bytes().all(|b| matches!(b, b'a'..=b'p')))
        }) {
            return Err("Invalid extension ID in externally_connectable.".into());
        }
    }
    Ok(())
}

fn check_sites(patterns: &[String]) -> Result<(), String> {
    if patterns.iter().all(|pattern| site_pattern(pattern)) {
        Ok(())
    } else {
        Err("The extension declares an invalid or unsupported site access pattern.".into())
    }
}

fn site_pattern(pattern: &str) -> bool {
    if pattern == "<all_urls>" {
        return true;
    }
    if pattern.contains("__MSG_")
        || pattern.contains('\\')
        || pattern.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let Some((scheme, rest)) = pattern.split_once("://") else {
        return false;
    };
    let Some((host, _)) = rest.split_once('/') else {
        return false;
    };
    if scheme == "file" {
        return host.is_empty();
    }
    if !matches!(scheme, "*" | "https" | "http" | "ftp" | "ws" | "wss") {
        return false;
    }
    let host = match host.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => {
            if port != "*"
                && (!port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().is_err())
            {
                return false;
            }
            host
        }
        _ => host,
    };
    if host == "*" {
        return true;
    }
    let host = host.strip_prefix("*.").unwrap_or(host);
    !host.is_empty() && !host.contains(['*', '@', '?', '#', '%']) && url::Host::parse(host).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_access_requires_explicit_patterns() {
        for pattern in [
            "<all_urls>",
            "*://*.example.org/*",
            "file:///*",
            "http://[::1]:8080/*",
        ] {
            assert!(site_pattern(pattern), "{pattern}");
        }
        for pattern in [
            "",
            "https://",
            "https://host",
            "https://good@other/*",
            "https://example.*/*",
            "https://__MSG_host__/*",
            "https://host/\n*",
        ] {
            assert!(!site_pattern(pattern), "{pattern}");
        }
    }
}
