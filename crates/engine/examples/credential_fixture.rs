//! Seed one public synthetic login through the WebView2 UI in the hosted fixture.

use engine::{Event, SendEvent};
use std::{
    env, fs,
    io::{self, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings4;
use windows::{
    core::{w, Interface, BOOL, HSTRING},
    Win32::{
        Foundation::{HWND, RECT},
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetClientRect, IsWindow,
            PeekMessageW, ShowWindow, TranslateMessage, MSG, PM_REMOVE, SW_SHOW, WINDOW_EX_STYLE,
            WM_CLOSE, WS_OVERLAPPEDWINDOW,
        },
    },
};

const TIMEOUT: Duration = Duration::from_secs(18);

fn main() {
    let mut args = env::args_os().skip(1);
    assert_eq!(args.next().as_deref(), Some("--data-dir".as_ref()));
    let root = PathBuf::from(args.next().expect("missing fixture data directory"));
    let port: u16 = args
        .next()
        .and_then(|value| value.into_string().ok())
        .and_then(|value| value.parse().ok())
        .filter(|&port| port != 0)
        .expect("missing loopback fixture port");
    assert!(args.next().is_none());
    eprintln!("seed-stage verify-empty-profile");
    let dir = checked_profile(&root, port);
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.expect("initialize COM");
    seed(&dir, port);
    unsafe { CoUninitialize() };
}

fn checked_profile(root: &Path, port: u16) -> PathBuf {
    for (key, value) in [
        ("GITHUB_ACTIONS", "true"),
        ("GITHUB_EVENT_NAME", "workflow_dispatch"),
        ("GITHUB_REPOSITORY", "FahadArfin/Astra-Browser"),
        ("GITHUB_REF", "refs/heads/main"),
        (
            "GITHUB_WORKFLOW_REF",
            "FahadArfin/Astra-Browser/.github/workflows/windows-desktop.yml@refs/heads/main",
        ),
        ("RUNNER_ENVIRONMENT", "github-hosted"),
        ("RUNNER_OS", "Windows"),
        ("RUNNER_ARCH", "X64"),
        ("ImageOS", "win22"),
        ("ASTRA_DESKTOP_SCOPE", "credentials"),
    ] {
        assert_eq!(env::var(key).as_deref(), Ok(value), "invalid hosted scope");
    }
    assert_eq!(
        env::var_os("ASTRA_CREDENTIAL_FIXTURE_ROOT").as_deref(),
        Some(root.as_os_str())
    );
    let expected_args = format!(
        "--disable-background-networking --proxy-server=http://127.0.0.1:{port} --proxy-bypass-list=127.0.0.1"
    );
    assert_eq!(
        env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").as_deref(),
        Ok(expected_args.as_str())
    );

    let expected = root.canonicalize().expect("resolve hosted fixture root");
    let temp = env::temp_dir()
        .canonicalize()
        .expect("resolve temporary directory");
    let workspace = expected.parent().expect("missing fixture workspace");
    assert_eq!(workspace.parent(), Some(temp.as_path()));
    assert!(workspace
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("astra-wizard-")));
    assert_eq!(
        root.file_name().and_then(|name| name.to_str()),
        Some("credential-profile")
    );
    let profile = root.join("profiles").join("Default");
    let dir = profile.join("WebView2");
    for path in [
        root.to_owned(),
        root.join("profiles"),
        profile.clone(),
        dir.clone(),
    ] {
        let properties = path
            .symlink_metadata()
            .expect("check fixture profile directory");
        assert!(properties.is_dir() && properties.file_attributes() & 0x400 == 0);
    }
    assert_eq!(
        dir.canonicalize().ok(),
        Some(expected.join("profiles/Default/WebView2"))
    );
    for marker in [
        root.join(".astra-data-v1"),
        profile.join(".astra-profile-v1"),
    ] {
        let properties = marker
            .symlink_metadata()
            .expect("check Astra fixture marker");
        assert!(
            properties.is_file()
                && properties.len() == 0
                && properties.file_attributes() & 0x400 == 0
        );
    }
    assert!(fs::read_dir(&dir)
        .expect("confirm an empty fixture engine directory")
        .next()
        .is_none());
    dir
}

fn seed(dir: &Path, port: u16) {
    eprintln!("seed-stage create-host-window");
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("Astra credential seed fixture"),
            WS_OVERLAPPEDWINDOW,
            80,
            80,
            900,
            680,
            None,
            None,
            None,
            None,
        )
    }
    .expect("create the fixture window");
    let (tx, rx) = mpsc::channel();
    let send: SendEvent = Rc::new(move |event| {
        let _ = tx.send(event);
    });
    eprintln!("seed-stage initialize-webview-environment");
    engine::initialize(dir, false, false, false, send.clone())
        .expect("initialize fixture WebView2");
    let Event::Ready(environment) = receive(&rx) else {
        panic!("fixture environment unavailable")
    };
    eprintln!("seed-stage create-webview-controller");
    environment
        .create(hwnd.0 as isize, 1, false, &model::Settings::default(), send)
        .expect("create fixture WebView2 controller");
    let view = loop {
        match receive(&rx) {
            Event::Created(_, view) => break view,
            Event::Error(_, _) => panic!("fixture controller unavailable"),
            _ => {}
        }
    };
    let mut pid = 0;
    eprintln!("seed-stage configure-password-saving");
    unsafe {
        let settings = view
            .core
            .Settings()
            .unwrap()
            .cast::<ICoreWebView2Settings4>()
            .unwrap();
        settings
            .SetIsPasswordAutosaveEnabled(true)
            .expect("opt the disposable fixture into saving");
        let mut saving = BOOL::from(false);
        settings.IsPasswordAutosaveEnabled(&mut saving).unwrap();
        assert!(saving.as_bool(), "WebView2 did not enable fixture autosave");
        view.core.BrowserProcessId(&mut pid).unwrap();
        assert_ne!(pid, 0);
        let mut bounds = RECT::default();
        GetClientRect(hwnd, &mut bounds).unwrap();
        view.controller.SetBounds(bounds).unwrap();
        let _ = ShowWindow(hwnd, SW_SHOW);
        view.controller.SetIsVisible(true).unwrap();
        eprintln!("seed-stage navigate-loopback-form");
        view.core
            .Navigate(&HSTRING::from(format!("http://127.0.0.1:{port}/login")))
            .unwrap();
    }
    println!("ready {pid}");
    io::stdout().flush().expect("announce fixture readiness");
    let deadline = Instant::now() + Duration::from_secs(65);
    while unsafe { IsWindow(Some(hwnd)) }.as_bool() && pump(Some(hwnd)) {
        assert!(Instant::now() < deadline, "fixture window was not closed");
        // Consume page events without emitting addresses, form contents, or titles.
        rx.try_iter().for_each(drop);
    }
    drop(view);
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        unsafe { DestroyWindow(hwnd) }.expect("close the fixture window");
    }
}

fn receive(events: &mpsc::Receiver<Event>) -> Event {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Ok(event) = events.try_recv() {
            return event;
        }
        assert!(
            Instant::now() < deadline,
            "timed out initializing fixture WebView2"
        );
        pump(None);
    }
}

fn pump(close_after_view: Option<HWND>) -> bool {
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            if message.message == WM_CLOSE && Some(message.hwnd) == close_after_view {
                return false;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    thread::sleep(Duration::from_millis(5));
    true
}
