//! Install one origin as a Windows shortcut. The app uses its own website data.

mod window;
pub(super) use window::run;

use crate::{platform::quote_windows_argument, profiles::Profile};
use engine::DocumentStamp;
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::Path,
    process,
    time::{SystemTime, UNIX_EPOCH},
};
use ui::dialog;
use windows::{
    core::{Interface, HSTRING},
    Win32::{
        System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER},
        UI::Shell::{IShellLinkW, ShellLink},
    },
};
use windows_sys::Win32::{Foundation::HWND, Storage::FileSystem::MoveFileW};

pub(super) fn install(
    hwnd: HWND,
    profile: &Profile,
    origin: &str,
    document: &DocumentStamp,
) -> Result<(), String> {
    if !dialog::confirm(
        hwnd,
        "Install website as app",
        &format!(
            "{origin}\n\nCreate a Windows shortcut that opens this website in its own Astra window. The app keeps its own website data."
        ),
    ) {
        return Ok(());
    }
    let Some(path) = dialog::save_site_app_shortcut(hwnd, &shortcut_filename(origin)) else {
        return Ok(());
    };
    if !document.is_current() {
        return Err("The page changed while you were choosing a shortcut location.".into());
    }
    let executable =
        std::env::current_exe().map_err(|_| "Astra could not locate its executable.")?;
    save_shortcut(
        &path,
        &executable,
        &shortcut_arguments(profile, origin),
        origin,
    )?;
    dialog::info(
        hwnd,
        "Website app installed",
        "Open the Windows shortcut to launch the website app.",
    );
    Ok(())
}

fn shortcut_filename(origin: &str) -> String {
    let host = origin
        .split_once("://")
        .map_or(origin, |(_, authority)| authority);
    let label: String = host
        .chars()
        .take(120)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    format!("{} (Astra).lnk", label.trim_matches(['.', '-']))
}

fn shortcut_arguments(profile: &Profile, origin: &str) -> OsString {
    let mut arguments = OsString::from("--site-app ");
    arguments.push(quote_windows_argument(OsStr::new(origin)));
    arguments.push(" --data-dir ");
    arguments.push(quote_windows_argument(profile.root.as_os_str()));
    arguments.push(" --profile ");
    arguments.push(quote_windows_argument(OsStr::new(&profile.name)));
    if profile.require_unelevated {
        arguments.push(" --require-unelevated");
    }
    arguments
}

fn save_shortcut(
    destination: &Path,
    executable: &Path,
    arguments: &OsStr,
    origin: &str,
) -> Result<(), String> {
    let folder = destination
        .parent()
        .filter(|_| destination.is_absolute())
        .filter(|_| {
            destination
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| !name.contains(':'))
        })
        .filter(|_| {
            destination
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"))
        })
        .ok_or("Choose a Windows shortcut filename ending in .lnk.")?;
    match destination.symlink_metadata() {
        Ok(_) => return Err("Choose a new name for the website app shortcut.".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Astra could not check the shortcut location ({error})."
            ))
        }
    }

    let executable = HSTRING::from(executable.as_os_str());
    let arguments = HSTRING::from(arguments);
    let description = HSTRING::from(format!("Open {origin} in its Astra website app"));
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staging = folder.join(format!(".astra-shortcut-{}-{stamp}", process::id()));
    fs::create_dir(&staging)
        .map_err(|error| format!("Astra could not prepare the shortcut ({error})."))?;
    let temporary = staging.join("website.lnk");
    let temporary_name = HSTRING::from(temporary.as_os_str());
    let destination = HSTRING::from(destination.as_os_str());

    // A Shell Link holds a native executable and arguments. Persist it in a
    // private staging directory, then publish with a non-replacing rename.
    let result = (|| unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&executable)?;
        link.SetIconLocation(&executable, 0)?;
        link.SetArguments(&arguments)?;
        let mut read_back = vec![0; arguments.len() + 2];
        link.GetArguments(&mut read_back)?;
        if read_back.split(|unit| *unit == 0).next() != Some(&*arguments) {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        link.SetDescription(&description)?;
        link.cast::<IPersistFile>()?.Save(&temporary_name, false)
    })()
    .map_err(|error| format!("Astra could not create the website app shortcut ({error})."))
    .and_then(|()| {
        let moved = unsafe { MoveFileW(temporary_name.as_ptr(), destination.as_ptr()) };
        if moved == 0 {
            Err(format!(
                "Astra could not save the shortcut. Choose an unused name in a writable folder ({0}).",
                io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    });
    let _ = fs::remove_file(temporary);
    let _ = fs::remove_dir(staging);
    result
}

#[cfg(test)]
mod tests {
    use super::shortcut_filename;
    use model::navigation::site_app_origin;

    #[test]
    fn install_targets_use_only_the_canonical_site_origin() {
        assert_eq!(
            site_app_origin("https://éxample.test:443/private?token=secret#account"),
            Some("https://xn--xample-9ua.test".into())
        );
        assert_eq!(
            site_app_origin("http://127.0.0.1:8901/account"),
            Some("http://127.0.0.1:8901".into())
        );
        for unsafe_url in [
            "http://example.test",
            "https://example.test@othersite.test",
            "https:///example.test",
            "file:///C:/Windows",
            "javascript:alert(1)",
        ] {
            assert_eq!(site_app_origin(unsafe_url), None);
        }
        assert_eq!(
            shortcut_filename("http://[::1]:8000"),
            "1--8000 (Astra).lnk"
        );
    }
}
