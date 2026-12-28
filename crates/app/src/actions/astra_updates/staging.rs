//! One per-profile slot. Checking a newer release never starts its installer.
use super::*;
use std::{
    fs::{self, File, OpenOptions},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    sync::Mutex,
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
};

pub(super) const TRANSFER_BUDGET: Duration = Duration::from_secs(90);
const MAX_BYTES: u64 = 64 * 1024 * 1024;
const PREF: &str = ".astra-download-updates-v1";
const IO_ERROR: &str =
    "Astra couldn't save the update. Check available space and profile permissions.";
const INVALID: &str =
    "The update didn't match the official release. No installer was started. Check again later.";
const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
static LAST: Mutex<Option<Instant>> = Mutex::new(None);
static READY: Mutex<Option<Ready>> = Mutex::new(None);

#[derive(Clone)]
struct Ready {
    path: PathBuf,
    version: String,
    expected: String,
    portable: bool,
}

pub(in crate::actions) fn automatic(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(PREF)).is_ok_and(|m| {
        m.is_file() && m.len() == 0 && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
    })
}

pub(in crate::actions) fn ready() -> bool {
    READY.lock().is_ok_and(|r| r.is_some())
}

pub(in crate::actions) fn toggle(owner: HWND, dir: &Path) {
    let path = dir.join(PREF);
    let turn_on = !automatic(dir);
    if turn_on && !dialog::confirm(owner,TITLE,"Check GitHub shortly after opening Astra and every six hours while it stays open?\n\nAstra downloads newer stable builds in the background. You'll decide when to install. Private windows don't check for updates.") {return}
    let result = if turn_on {
        File::create_new(path).map(drop)
    } else {
        fs::remove_file(path)
    };
    if result.is_err() {
        dialog::info(
            owner,
            TITLE,
            "Astra couldn't change your update preference.",
        );
        return;
    }
    if turn_on {
        if let Ok(mut last) = LAST.lock() {
            *last = None;
        }
        tick(dir);
    }
}

pub(crate) fn tick(dir: &Path) {
    let Ok(mut last) = LAST.lock() else { return };
    if last.is_some_and(|t| t.elapsed() < INTERVAL) {
        return;
    }
    if !automatic(dir) || Check::start(Some(dir.to_owned()), true).is_ok() {
        *last = Some(Instant::now());
    }
}

fn redirect_target(location: &str) -> Result<String, &'static str> {
    let url = model::navigation::web_url(location).ok_or(INVALID)?;
    if url.scheme() != "https"
        || url.host_str() != Some("release-assets.githubusercontent.com")
        || url.port().is_some()
        || url.fragment().is_some()
        || !url.path().starts_with("/github-production-release-asset/")
    {
        return Err(INVALID);
    }
    Ok(url[url::Position::BeforePath..].to_owned())
}

fn redirect(request: &Handle) -> Result<String, &'static str> {
    let mut buffer = vec![0u16; 8192];
    let mut bytes = (buffer.len() * 2) as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.raw(),
            WINHTTP_QUERY_LOCATION,
            null(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
            null_mut(),
        )
    } == 0
        || bytes as usize > buffer.len() * 2
        || !bytes.is_multiple_of(2)
    {
        return Err(INVALID);
    }
    let value = String::from_utf16(&buffer[..bytes as usize / 2]).map_err(|_| INVALID)?;
    redirect_target(&value)
}

fn download(
    release: &ComparedRelease,
    name: &str,
    file: &mut File,
    budget: &dyn Fn() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let session = session()?;
    // Both the tag and the package filename come from strict numeric parsing.
    let path = format!(
        "/FahadArfin/Astra-Browser/releases/download/{}/{name}",
        release.tag
    );
    let (_h, first) = request(&session, "github.com", &path, budget)?;
    let redirected;
    let stream = match first.status()? {
        200 => &first,
        302 | 303 | 307 | 308 => {
            let path = redirect(&first)?;
            redirected = request(
                &session,
                "release-assets.githubusercontent.com",
                &path,
                budget,
            )?;
            if redirected.1.status()? != 200 {
                return Err(NETWORK_ERROR);
            }
            &redirected.1
        }
        _ => return Err(NETWORK_ERROR),
    };
    let mut total = 0u64;
    let mut chunk = [0u8; 64 * 1024];
    loop {
        budget()?;
        let mut count = 0;
        if unsafe {
            WinHttpReadData(
                stream.raw(),
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut count,
            )
        } == 0
        {
            return Err(NETWORK_ERROR);
        }
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > MAX_BYTES {
            return Err(INVALID);
        }
        file.write_all(&chunk[..count as usize])
            .map_err(|_| IO_ERROR)?;
    }
    file.sync_all().map_err(|_| IO_ERROR)
}

fn verified(path: &Path, expected: &str) -> Result<File, &'static str> {
    // Keep the verified handle open through the explicit shell handoff.
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| IO_ERROR)?;
    let meta = file.metadata().map_err(|_| IO_ERROR)?;
    if !meta.is_file()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !(1..=MAX_BYTES).contains(&meta.len())
    {
        return Err(INVALID);
    }
    let hash = crate::hash::sha256(&mut file).map_err(|_| IO_ERROR)?;
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    if hex != expected {
        return Err(INVALID);
    }
    Ok(file)
}

fn portable() -> bool {
    std::env::current_exe().ok().is_some_and(|exe| {
        exe.with_file_name("Launch Astra Portable.cmd").is_file()
            && !exe.with_file_name("Uninstall Astra Browser.exe").is_file()
    })
}

pub(super) fn prepare(
    dir: &Path,
    release: &ComparedRelease,
    stop: &AtomicBool,
    background: bool,
) -> Result<(), &'static str> {
    if release.order != Ordering::Greater {
        return Ok(());
    }
    let portable = portable();
    let suffix = if portable {
        "-portable.zip"
    } else {
        "-Setup.exe"
    };
    let (name, expected) = release
        .packages
        .iter()
        .find(|(name, _)| name.ends_with(suffix))
        .ok_or(INCOMPLETE_RELEASE)?;
    let root = dir.join("Updates");
    if let Err(err) = fs::create_dir(&root) {
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(IO_ERROR);
        }
    }
    let meta = fs::symlink_metadata(&root).map_err(|_| IO_ERROR)?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(IO_ERROR);
    }
    let path = root.join(if portable {
        "Astra-portable.zip"
    } else {
        "Astra-Setup.exe"
    });
    let start = Instant::now();
    let budget = || {
        if stop.load(AtomicOrdering::Acquire) {
            Err("Download cancelled.")
        } else if start.elapsed() >= TRANSFER_BUDGET {
            Err(TIMED_OUT)
        } else {
            Ok(())
        }
    };
    if verified(&path, expected).is_err() {
        let partial = root.join(format!("download-{}.part", std::process::id()));
        let mut file = File::create_new(&partial).map_err(|_| IO_ERROR)?;
        let result = (|| {
            let result = download(release, name, &mut file, &budget);
            drop(file);
            result?;
            drop(verified(&partial, expected)?);
            // Keep Windows' normal internet-origin prompts on the downloaded file.
            let mut zone = partial.as_os_str().to_owned();
            zone.push(":Zone.Identifier");
            fs::write(zone, b"[ZoneTransfer]\r\nZoneId=3\r\n").map_err(|_| IO_ERROR)?;
            budget()?;
            if background && !automatic(dir) {
                return Err("Automatic downloads were turned off.");
            }
            fs::rename(&partial, &path).map_err(|_| IO_ERROR)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&partial);
        }
        result?;
    }
    *READY.lock().map_err(|_| IO_ERROR)? = Some(Ready {
        path,
        version: release.tag.clone(),
        expected: expected.clone(),
        portable,
    });
    Ok(())
}

pub(super) fn offer(hwnd: HWND) -> bool {
    let Some(item) = READY.lock().ok().and_then(|v| v.clone()) else {
        return false;
    };
    let (action, hint) = if item.portable {
        ("Open portable ZIP","Extract the ZIP into a fresh folder. Close Astra before moving your profile. The upgrade steps are in QUICKSTART.txt.")
    } else {
        (
            "Open Setup and close this session",
            "Save your work first. Close other Astra windows before continuing in Setup.",
        )
    };
    let message=format!("The download matches the SHA-256 digest on GitHub. This check does not authenticate the publisher. Astra is an unsigned evaluation build.\n\n{hint}");
    let heading = format!("Astra {} is ready", item.version);
    let choice = TaskPage {
        title: TITLE,
        instruction: &heading,
        content: &message,
        buttons: &[(100, action), (101, "Later")],
        default_button: Some(101),
        stack_actions: true,
        ..TaskPage::default()
    }
    .show(hwnd);
    if choice != Some(100) {
        return false;
    }
    let Ok(_lock) = verified(&item.path, &item.expected) else {
        if let Ok(mut held) = READY.lock() {
            *held = None
        }
        dialog::info(hwnd, TITLE, INVALID);
        return false;
    };
    let target: Vec<u16> = item.path.as_os_str().encode_wide().chain([0]).collect();
    if unsafe {
        ShellExecuteW(
            hwnd,
            w!("open"),
            target.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as isize
    } <= 32
    {
        dialog::info(
            hwnd,
            TITLE,
            "Windows did not open the update. You can try again from About Astra.",
        );
        return false;
    }
    !item.portable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_redirect_is_https_and_host_bound() {
        let path = "/github-production-release-asset/23/package?download=1";
        let good = format!("https://release-assets.githubusercontent.com{path}");
        assert_eq!(redirect_target(&good).as_deref(), Ok(path));
        for invalid in [
            "http://release-assets.githubusercontent.com",
            "https://user@release-assets.githubusercontent.com",
            "https://release-assets.githubusercontent.com.evil.invalid",
            "https://release-assets.githubusercontent.com:8443",
            "https://github.com",
        ] {
            assert!(redirect_target(&format!("{invalid}{path}")).is_err());
        }
    }

    #[test]
    #[ignore = "Downloads current GitHub release files into a disposable directory without launching them"]
    fn live_stable_download_only() {
        let stop = AtomicBool::new(false);
        let body = fetch_metadata(&stop).unwrap();
        let release = compare_release(&body, "0.0.0").unwrap();
        let root = std::env::temp_dir().join(format!(
            "astra-update-smoke-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        assert!(!automatic(&root));
        File::create_new(root.join(PREF)).unwrap();
        assert!(automatic(&root));
        prepare(&root, &release, &stop, true).unwrap();
        let ready = READY.lock().unwrap().take().unwrap();
        assert!(verified(&ready.path, &ready.expected).is_ok());
        assert!(verified(&ready.path, &"0".repeat(64)).is_err());
        for (name, digest) in &release.packages {
            if name.ends_with("-Setup.exe") {
                continue;
            }
            let dest = root.join("staged.part");
            let mut handle = File::create_new(&dest).unwrap();
            download(&release, name, &mut handle, &|| Ok(())).unwrap();
            drop(handle);
            assert!(verified(&dest, digest).is_ok());
            fs::remove_file(dest).unwrap();
        }
        fs::remove_file(ready.path).unwrap();
        fs::remove_dir(root.join("Updates")).unwrap();
        fs::remove_file(root.join(PREF)).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
