//! Opt-in, out-of-process Servo. Never implicitly route a tab to it.
use crate::{
    dialog, navigation,
    webrust2_routes::{Engine, Request},
    HWND,
};
use std::{
    env,
    fs::OpenOptions,
    io::Read,
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    process::{Child, Command, Stdio},
};
use url::Host;
use windows_sys::Win32::{
    Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE},
    Storage::FileSystem::FILE_SHARE_READ,
    System::Threading::CREATE_NO_WINDOW,
};

const TITLE: &str = "WebRust2 · Experimental";
const SETUP:&str="Install WebRust2 0.1.0 in the WebRust2 folder next to astra.exe and run the included Servo setup helper. Use only the matching release from https://github.com/FahadArfin/WebRust2/releases/tag/v0.1.0";
const DIGEST: &str = "aada7fc12bf88ec2385f77ef954de50ed586f402fbd8e4ee5a074ecd9f424bf1";

fn address(raw: &str) -> Option<String> {
    if raw.len() > 8192 || raw.contains('\\') {
        return None;
    }
    if let Some(player) = model::player::local(raw) {
        return Some(player.website());
    }
    let url = navigation::storable_url(raw)?;
    if url.host_str() == Some(model::player::HOST) {
        return None;
    }
    let local = match url.host()? {
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
        Host::Domain(_) => false,
    };
    (url.scheme() == "https" || local).then(|| url.to_string())
}

fn approved(body: &[u8]) -> bool {
    let mut digest = [0_u8; 32];
    // SAFETY: the bounded input and the 32-byte output are separate live buffers.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            body.as_ptr(),
            body.len() as u32,
            digest.as_mut_ptr(),
            32,
        )
    };
    status >= 0
        && digest
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>()
            == DIGEST
}

fn launch(url: &str) -> Result<Child, String> {
    let exe = env::current_exe().map_err(|_| SETUP)?;
    let folder = exe.parent().ok_or(SETUP)?.join("WebRust2");
    let binary = folder.join("webrust2.exe");
    if !folder.join("servo/servoshell.exe").is_file() || !folder.join("servo/resources").is_dir() {
        return Err(SETUP.into());
    }
    // Keep the exact helper open without write/delete sharing until spawn returns.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&binary)
        .map_err(|_| SETUP)?;
    let mut body = Vec::new();
    (&file)
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut body)
        .map_err(|_| SETUP)?;
    if body.len() > 4 * 1024 * 1024 || !approved(&body) {
        return Err(format!(
            "The installed WebRust2 host does not match Astra’s tested version.\n\n{SETUP}"
        ));
    }
    drop(body);
    Command::new(binary)
        .current_dir(folder)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Could not start WebRust2. {e}"))
}

const BAD_URL:&str="Use one public HTTPS address without credentials or sign-in tokens. Local HTTP testing requires a numeric loopback address.";
const FAILURE:&str="The Servo session failed. Check the WebRust2 runtime installation or reopen the site normally in Astra.";

pub(super) fn direct() -> Result<(), String> {
    let mut args = env::args_os().skip(2);
    let url = args
        .next()
        .and_then(|s| s.to_str().and_then(address))
        .filter(|_| args.next().is_none())
        .ok_or(BAD_URL)?;
    let mut child = launch(&url)?;
    child
        .wait()
        .ok()
        .filter(|s| s.success())
        .map(|_| ())
        .ok_or_else(|| FAILURE.into())
}

pub(super) enum Choice {
    Tab(engine::player::Player),
    Window(Request),
}

pub(super) fn offer(hwnd: HWND, active: &str) -> Result<Option<Choice>, String> {
    let initial = address(active).unwrap_or_default();
    let Some(input) = dialog::ask(
        hwnd, TITLE,
        "Enter a public URL. YouTube and Twitch links offer a choice of players. Other sites open in stock Servo. Servo has no security sandbox. Avoid private links and sign-ins.",
        &initial,
    ) else { return Ok(None) };
    let url = address(&input).ok_or(BAD_URL)?;
    if let Some(target) = model::player::from_site(&url) {
        let site = target.website();
        let choices = [
            "Play here with WebView2".to_owned(),
            "Open in Servo MSE · optional, unsandboxed player".to_owned(),
            "Open in Firefox Gecko · optional, separate profile".to_owned(),
            "Try the full page in stock Servo".to_owned(),
        ];
        match dialog::pick(hwnd, "WebRust2 · Choose playback engine", &choices) {
            Some(0) => {
                return engine::player::Player::parse(&site)
                    .map(|player| Some(Choice::Tab(player)))
                    .ok_or_else(|| BAD_URL.into())
            }
            Some(index @ (1 | 2)) => {
                let engine = if index == 1 {
                    Engine::Mse
                } else {
                    Engine::Gecko
                };
                return Request::new(engine, &site).map(|request| Some(Choice::Window(request)));
            }
            Some(3) => {}
            _ => return Ok(None),
        }
    }
    let mut child = launch(&url)?;
    // Windows releases the process handle on drop. Give immediate startup
    // failures a chance to surface without blocking the browser event loop.
    std::thread::Builder::new().name("Servo session".into()).spawn(move || {
        if !child.wait().is_ok_and(|s|s.success()){
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(std::ptr::null_mut(),windows_sys::w!("Servo exited unexpectedly. Check WebRust2 setup or reopen the site normally in Astra."),windows_sys::w!("WebRust2"),0x30); }
        }
    }).map_err(|e|format!("WebRust2 opened but could not be monitored. {e}"))?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_private_and_non_web_addresses() {
        for s in [
            "javascript:alert(1)",
            "https://u:p@host/",
            "file:///c:/x",
            "http://example.org",
            "https://example.org/?access_token=secret",
            "https://io.github.fahadarfin.astrabrowser/unknown",
        ] {
            assert!(address(s).is_none(), "{s}");
        }
        assert_eq!(
            address("http://127.0.0.1:1234/page").as_deref(),
            Some("http://127.0.0.1:1234/page")
        );
        assert_eq!(
            address("https://io.github.fahadarfin.astrabrowser/youtube/8aGhZQkoFbQ").as_deref(),
            Some("https://www.youtube.com/watch?v=8aGhZQkoFbQ")
        );
        assert!(!approved(b"not an executable"));
    }
}
