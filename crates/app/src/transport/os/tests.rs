use super::{Controls, MediaPlaybackStatus};
use crate::transport::BUTTON;
use std::{
    env,
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    ptr::null_mut,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::core::w;
use windows_sys::Win32::{
    Foundation::HWND,
    System::Threading::CREATE_NO_WINDOW,
    UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, IsWindowVisible, PeekMessageW,
        TranslateMessage, MSG, PM_REMOVE,
    },
};

mod webview;

const FIXTURE: &str = include_str!("../../../../../tests/media_session_live.py");
const SESSION_CHECK: &str = "function Test-Fixture($session, [int]$milliseconds) {";
const RESTRICT_TO_OWNER: &str = r#"
    $owner = $env:ASTRA_TEST_NATIVE_OWNER
    $name = [System.IO.Path]::GetFileName($owner)
    $source = $session.SourceAppUserModelId
    if ($source -ine $owner -and $source -ine $name) { return $false }
"#;

#[test]
#[ignore = "requires live Windows system media transport on the current desktop"]
fn live_smtc_window_round_trip() {
    let deadline = Instant::now() + Duration::from_secs(8);
    let pid = std::process::id();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let title = format!("Astra SMTC routing test {pid}-{stamp}");
    let artist = format!("Astra disposable window {pid}-{stamp}");
    let cookie = (stamp as usize ^ pid as usize).max(1);
    let window = TestWindow::new();
    let controls = Controls::new(window.0, cookie).expect("create Windows controls for test HWND");
    controls
        .update(&title, &artist, true)
        .expect("publish test SMTC metadata");
    assert!(controls
        .controls
        .IsEnabled()
        .expect("read the local SMTC enable state"));
    assert_eq!(
        controls
            .controls
            .PlaybackStatus()
            .expect("read the local SMTC playback state"),
        MediaPlaybackStatus::Playing,
    );

    // Use the same cross-process observer as the browser playback fixture. This test
    // exercises command routing only and does not create or play any media.
    let script = observer_script();
    let target = ObserverTarget {
        window: window.0,
        cookie,
        title: &title,
        artist: &artist,
    };
    target.round_trip(&script, deadline, "pause", 2, || {
        controls
            .update(&title, &artist, false)
            .expect("publish paused state");
    });
    target.round_trip(&script, deadline, "play", 1, || {
        controls
            .update(&title, &artist, true)
            .expect("publish playing state");
    });
    drop(controls);
}

struct TestWindow(HWND);

impl TestWindow {
    fn new() -> Self {
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC").as_ptr(),
                w!("Astra SMTC routing fixture").as_ptr(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        assert!(
            !hwnd.is_null(),
            "could not create test window: {}",
            std::io::Error::last_os_error()
        );
        let window = Self(hwnd);
        assert_eq!(unsafe { IsWindowVisible(window.0) }, 0);
        window
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

fn observer_script() -> String {
    let script = FIXTURE
        .split_once("WINRT = r\"\"\"")
        .and_then(|(_, tail)| tail.split_once("\"\"\""))
        .expect("extract the existing WinRT observer script")
        .0;
    let (before, after) = script
        .split_once(SESSION_CHECK)
        .expect("scope metadata lookup to the test executable before using the observer");
    format!("{before}{SESSION_CHECK}{RESTRICT_TO_OWNER}{after}")
}

struct ObserverTarget<'a> {
    window: HWND,
    cookie: usize,
    title: &'a str,
    artist: &'a str,
}

impl ObserverTarget<'_> {
    fn round_trip(
        &self,
        script: &str,
        deadline: Instant,
        action: &str,
        expected: isize,
        mut acknowledge: impl FnMut(),
    ) {
        let mut observer = Observer::start(self, action, deadline);
        let mut input = observer.0.stdin.take().expect("piped observer stdin");
        let script = script.to_owned();
        let writer = thread::spawn(move || input.write_all(script.as_bytes()));

        let mut received = false;
        while Instant::now() < deadline {
            pump_messages(deadline, |message| {
                assert_eq!(message.hwnd, self.window, "unexpected SMTC window");
                assert_eq!(message.wParam, self.cookie, "unexpected SMTC cookie");
                assert_eq!(message.lParam, expected, "unexpected SMTC action");
                assert!(!received, "duplicate {action} SMTC command");
                received = true;
                acknowledge();
            });
            if let Some(status) = observer.0.try_wait().expect("poll the WinRT observer") {
                let mut error = String::new();
                observer
                    .0
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut error)
                    .unwrap();
                assert!(
                    status.success(),
                    "Windows media {action} failed: {}",
                    error.trim()
                );
                writer
                    .join()
                    .expect("observer script writer panicked")
                    .expect("write observer script");
                assert!(
                    received,
                    "Windows accepted {action} without posting to the owner"
                );
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("Windows media {action} exceeded the routing test deadline (message received: {received})");
    }
}

fn pump_messages(deadline: Instant, mut button: impl FnMut(&MSG)) {
    let mut message = MSG::default();
    // Pump the entire apartment, including any internal COM windows.
    while Instant::now() < deadline
        && unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0
    {
        if message.message == BUTTON {
            button(&message);
        } else {
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

struct Observer(Child);

impl Observer {
    fn start(target: &ObserverTarget<'_>, action: &str, deadline: Instant) -> Self {
        let windows = PathBuf::from(env::var_os("SystemRoot").expect("Windows system root"));
        let powershell = windows.join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let time_left = deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(Duration::from_millis(500))
            .min(Duration::from_millis(3500));
        assert!(
            !time_left.is_zero(),
            "test deadline elapsed before {action}"
        );
        Self(
            Command::new(powershell)
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-MTA",
                    "-Command",
                    "& ([ScriptBlock]::Create([Console]::In.ReadToEnd()))",
                ])
                .env(
                    "ASTRA_TEST_NATIVE_OWNER",
                    env::current_exe().expect("test executable path"),
                )
                .env("ASTRA_TEST_MEDIA_TITLE", target.title)
                .env("ASTRA_TEST_MEDIA_ARTIST", target.artist)
                .env("ASTRA_TEST_MEDIA_ACTION", action)
                .env(
                    "ASTRA_TEST_MEDIA_WAIT_MS",
                    time_left.as_millis().to_string(),
                )
                .env_remove("ASTRA_TEST_MEDIA_SOURCE")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .expect("start a hidden WinRT observer"),
        )
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
