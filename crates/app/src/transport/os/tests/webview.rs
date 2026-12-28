use super::{observer_script, pump_messages, Controls, ObserverTarget, TestWindow};
use engine::{
    media::{hardware_command, Command},
    transport::{observe, Snapshot},
    Event, View,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::VecDeque,
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    ptr::null,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, Microsoft::Web::WebView2::Win32::ICoreWebView2,
};
use windows::{
    core::{w, HSTRING},
    Win32::Foundation::RECT,
};
use windows_sys::Win32::{
    System::Ole::{OleInitialize, OleUninitialize},
    UI::WindowsAndMessaging::IsWindowVisible,
};

#[test]
#[ignore = "requires WebView2 and Windows media transport on the active Windows desktop"]
fn live_smtc_webview_playback_round_trip() {
    let deadline = Instant::now() + Duration::from_secs(9);
    let pid = std::process::id();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let title = format!("Astra SMTC playback test {pid}-{stamp}");
    let artist = format!("Astra disposable audio {pid}-{stamp}");
    let cookie = (stamp as usize ^ pid as usize).max(1);
    let profile = TestProfile::new(&format!("astra-smtc-test-{pid}-{stamp}"));
    let server = FixtureServer::start(&title, &artist);
    let apartment = OleApartment::initialize();
    let window = TestWindow::new();
    let events = Rc::new(RefCell::new(VecDeque::new()));
    let send: engine::SendEvent = {
        let events = events.clone();
        Rc::new(move |event| events.borrow_mut().push_back(event))
    };
    engine::initialize(&profile.path, false, false, false, send.clone())
        .expect("start fresh WebView2 environment");
    let environment = engine_event(
        &events,
        deadline,
        "WebView2 environment",
        |event| match event {
            Event::Ready(environment) => Some(environment),
            _ => None,
        },
    );
    environment
        .create(
            window.0 as isize,
            1,
            false,
            &model::Settings::default(),
            send,
        )
        .expect("create WebView2 for the hidden fixture window");
    let view = engine_event(
        &events,
        deadline,
        "WebView2 controller",
        |event| match event {
            Event::Created(1, view) => Some(view),
            _ => None,
        },
    );
    unsafe {
        view.controller
            .SetBounds(RECT {
                left: 0,
                top: 0,
                right: 320,
                bottom: 180,
            })
            .expect("size the WebView2 viewport");
        view.controller
            .SetIsVisible(true)
            .expect("enable the controller inside the hidden host");
        view.core
            .Navigate(&HSTRING::from(server.url.as_str()))
            .expect("navigate to local audio fixture");
    }
    assert_eq!(unsafe { IsWindowVisible(window.0) }, 0);
    engine_event(
        &events,
        deadline,
        "local fixture navigation",
        |event| match event {
            Event::Complete(1, success) => {
                assert!(success, "local audio fixture failed to load");
                Some(())
            }
            _ => None,
        },
    );
    let document = view
        .document_stamp()
        .expect("stamp the local fixture document");
    let player = Player {
        view: &view,
        url: &server.url,
        deadline,
    };
    player.start();
    player.advances_from(0.0);
    let controls =
        Controls::new(window.0, cookie).expect("connect hidden fixture to Windows media controls");
    let publish = |playing| {
        assert!(
            document.is_current(),
            "fixture navigated during the round trip"
        );
        let snapshot = player.snapshot();
        assert_eq!(snapshot.title, title);
        assert_eq!(snapshot.artist, artist);
        assert_eq!(snapshot.playing, playing);
        controls
            .update(&snapshot.title, &snapshot.artist, snapshot.playing)
            .expect("publish observed WebView2 state");
    };
    publish(true);

    let target = ObserverTarget {
        window: window.0,
        cookie,
        title: &title,
        artist: &artist,
    };
    let script = observer_script();
    let mut paused_at = None;
    target.round_trip(&script, deadline, "pause", 2, || {
        hardware_command(&view.core, &server.url, Command::Pause);
        paused_at = Some(player.stops());
        publish(false);
    });
    let paused_at = paused_at.expect("Windows pause must stop the media clock");
    target.round_trip(&script, deadline, "play", 1, || {
        hardware_command(&view.core, &server.url, Command::Play);
        player.advances_from(paused_at);
        publish(true);
    });
    assert_eq!(unsafe { IsWindowVisible(window.0) }, 0);
    drop(controls);
    drop(view);
    drop(environment);
    drop(events);
    drop(window);
    drop(apartment);
}

fn wait_for<T>(deadline: Instant, label: &str, mut poll: impl FnMut() -> Option<T>) -> T {
    while Instant::now() < deadline {
        pump_messages(deadline, |_| {
            panic!("unexpected SMTC command while waiting for {label}")
        });
        if let Some(value) = poll() {
            return value;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {label}");
}

fn engine_event<T>(
    events: &RefCell<VecDeque<Event>>,
    deadline: Instant,
    label: &str,
    mut select: impl FnMut(Event) -> Option<T>,
) -> T {
    wait_for(deadline, label, || loop {
        let event = events.borrow_mut().pop_front()?;
        match event {
            Event::Error(_, message) => {
                panic!("WebView2 error while waiting for {label}: {message}")
            }
            Event::Failed(_) => panic!("WebView2 failed while waiting for {label}"),
            event => {
                if let Some(value) = select(event) {
                    return Some(value);
                }
            }
        }
    })
}

struct Player<'a> {
    view: &'a View,
    url: &'a str,
    deadline: Instant,
}

#[derive(Deserialize)]
struct Clock {
    position: f64,
    paused: bool,
}

impl Player<'_> {
    fn start(&self) {
        // Activate only this test document. The browser still has to decode the
        // silent PCM fixture and advance an ordinary HTMLAudioElement clock.
        let url = json!(self.url);
        let started: bool = self.evaluate(&format!("location.href === {url} && (async () => {{ await document.querySelector('audio').play(); return true; }})()"), true);
        assert!(started, "WebView2 did not start the owned playback fixture");
    }

    fn clock(&self) -> Clock {
        self.evaluate("(() => { const p = document.querySelector('audio'); return {position: p.currentTime, paused: p.paused}; })()", false)
    }

    fn advances_from(&self, start: f64) {
        wait_for(
            self.deadline,
            "actual WebView2 media clock to advance",
            || {
                let clock = self.clock();
                (!clock.paused && clock.position >= start + 0.1).then_some(())
            },
        );
    }

    fn stops(&self) -> f64 {
        let position = wait_for(self.deadline, "WebView2 to pause", || {
            let clock = self.clock();
            clock.paused.then_some(clock.position)
        });
        let settle = Instant::now() + Duration::from_millis(120);
        wait_for(self.deadline, "paused clock verification interval", || {
            (Instant::now() >= settle).then_some(())
        });
        let after = self.clock();
        assert!(
            after.paused && (after.position - position).abs() < 0.02,
            "the audio clock advanced while paused"
        );
        after.position
    }

    fn snapshot(&self) -> Snapshot {
        let reply = Rc::new(RefCell::new(None));
        let output = reply.clone();
        observe(&self.view.core, self.url, move |snapshot| {
            output.replace(Some(snapshot));
        })
        .expect("request the engine media snapshot");
        wait_for(self.deadline, "engine media snapshot", || {
            reply.borrow_mut().take()
        })
        .expect("engine did not find the real playback fixture")
    }

    fn evaluate<T: DeserializeOwned>(&self, expression: &str, user_gesture: bool) -> T {
        evaluate(&self.view.core, self.deadline, expression, user_gesture)
    }
}

fn evaluate<T: DeserializeOwned>(
    core: &ICoreWebView2,
    deadline: Instant,
    expression: &str,
    user_gesture: bool,
) -> T {
    let output = Rc::new(RefCell::new(None));
    let reply = output.clone();
    let handler =
        CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, body| {
            reply.replace(Some(status.map(|()| body)));
            Ok(())
        }));
    let request = HSTRING::from(json!({"expression": expression, "awaitPromise": true, "returnByValue": true, "userGesture": user_gesture}).to_string());
    unsafe { core.CallDevToolsProtocolMethod(w!("Runtime.evaluate"), &request, &handler) }
        .expect("evaluate the owned audio fixture");
    let body = wait_for(deadline, "WebView2 script reply", || {
        output.borrow_mut().take()
    })
    .expect("read WebView2 script reply");
    let response: Value = serde_json::from_str(&body).expect("decode WebView2 script result");
    assert!(
        response.get("exceptionDetails").is_none(),
        "WebView2 fixture script failed: {response}"
    );
    serde_json::from_value(response["result"]["value"].clone())
        .expect("read the playback fixture result")
}

struct OleApartment;

impl OleApartment {
    fn initialize() -> Self {
        let result = unsafe { OleInitialize(null()) };
        assert!(result >= 0, "could not enter the fixture STA: {result:#x}");
        Self
    }
}

impl Drop for OleApartment {
    fn drop(&mut self) {
        unsafe { OleUninitialize() };
    }
}

struct TestProfile {
    path: PathBuf,
    resolved: PathBuf,
}

impl TestProfile {
    fn new(name: &str) -> Self {
        let temp = env::temp_dir();
        let path = temp.join(name);
        fs::create_dir(&path).expect("create an exclusive temporary WebView2 profile");
        let resolved = temp
            .canonicalize()
            .expect("resolve the temporary directory")
            .join(name);
        assert_eq!(path.canonicalize().unwrap(), resolved);
        Self { path, resolved }
    }
}

impl Drop for TestProfile {
    fn drop(&mut self) {
        // WebView2 closes its database files asynchronously after controller shutdown.
        let deadline = Instant::now() + Duration::from_millis(1500);
        while self
            .path
            .canonicalize()
            .is_ok_and(|target| target == self.resolved)
        {
            if fs::remove_dir_all(&self.resolved).is_ok() {
                return;
            }
            if Instant::now() >= deadline {
                eprintln!(
                    "WebView2 still holds the temporary fixture directory {}",
                    self.path.display()
                );
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

struct FixtureServer {
    url: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl FixtureServer {
    fn start(title: &str, artist: &str) -> Self {
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind the loopback audio fixture");
        listener
            .set_nonblocking(true)
            .expect("make fixture listener interruptible");
        let url = format!("http://{}/fixture", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let cancelled = stop.clone();
        let page = PAGE.replace(
            "@METADATA@",
            &json!({"title": title, "artist": artist}).to_string(),
        );
        let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
        let worker = thread::spawn(move || {
            while !cancelled.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let timeout = Some(Duration::from_millis(150));
                        let _ = stream.set_read_timeout(timeout);
                        let _ = stream.set_write_timeout(timeout);
                        let mut request = String::new();
                        if BufReader::new(&mut stream)
                            .take(4096)
                            .read_line(&mut request)
                            .is_ok()
                        {
                            let body = if request.starts_with("GET /fixture HTTP/") {
                                response.as_bytes()
                            } else {
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            };
                            let _ = stream.write_all(body);
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(error) => panic!("loopback playback fixture listener failed: {error}"),
                }
            }
        });
        Self {
            url,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

const PAGE: &str = r#"<!doctype html><meta charset="utf-8"><title>Astra SMTC playback test</title>
<audio preload="auto"></audio>
<script>
const rate = 8000;
const samples = rate * 30 * 2;
const wav = new ArrayBuffer(44 + samples);
const header = new DataView(wav);
const tag = (offset, value) => {
    for (let index = 0; index < value.length; index++) {
        header.setUint8(offset + index, value.charCodeAt(index));
    }
};
tag(0, 'RIFF'); header.setUint32(4, 36 + samples, true);
tag(8, 'WAVE'); tag(12, 'fmt '); header.setUint32(16, 16, true);
header.setUint16(20, 1, true); header.setUint16(22, 1, true);
header.setUint32(24, rate, true); header.setUint32(28, rate * 2, true);
header.setUint16(32, 2, true); header.setUint16(34, 16, true);
tag(36, 'data'); header.setUint32(40, samples, true);
document.querySelector('audio').src = URL.createObjectURL(new Blob([wav], {type: 'audio/wav'}));
navigator.mediaSession.metadata = new MediaMetadata(@METADATA@);
</script>"#;
