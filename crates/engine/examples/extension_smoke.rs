//! Run from the workspace root with `cargo run -p engine --example extension_smoke`.
//! Uses two child processes, a fresh temporary profile, and a loopback fixture.

use engine::{extensions, Event, SendEvent, View};
use std::{
    env, fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    path::Path,
    process::{self, Command},
    rc::Rc,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use webview2_com::ExecuteScriptCompletedHandler;
use windows::{
    core::{w, HSTRING, PWSTR},
    Win32::{
        Foundation::HWND,
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, TranslateMessage, MSG,
            PM_REMOVE, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        },
    },
};

const PROFILE_PREFIX: &str = "astra-extension-smoke-";
const EXTENSION_NAME: &str = "Astra synthetic extension smoke fixture";
type Completion<T> = Box<dyn FnOnce(Result<T, String>)>;

fn main() {
    let temp = std::path::absolute(env::temp_dir()).expect("resolve the temporary directory");
    let mut args = env::args_os().skip(1);
    if let Some(stage) = args.next() {
        let root = args.next().expect("missing disposable profile path");
        assert!(args.next().is_none(), "unexpected smoke check argument");
        let root = Path::new(&root);
        let name = root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        assert!(name.starts_with(PROFILE_PREFIX));
        assert_eq!(
            root.canonicalize().unwrap().parent(),
            Some(temp.canonicalize().unwrap().as_path())
        );
        match stage.to_str() {
            Some("install") => check(root, check_lifecycle),
            Some("restart") => check(root, check_restart),
            _ => panic!("unknown smoke check stage"),
        }
        return;
    }

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = temp.join(format!("{PROFILE_PREFIX}{}-{nonce}", process::id()));
    fs::create_dir(&root).expect("create the disposable smoke check folder");
    println!("Disposable fixture and profile: {}", root.display());

    let exe = env::current_exe().expect("locate the smoke check executable");
    for stage in ["install", "restart"] {
        let status = Command::new(&exe)
            .arg(stage)
            .arg(&root)
            .status()
            .expect("start the smoke check child process");
        assert!(
            status.success(),
            "extension smoke check failed during {stage}"
        );
    }
}

fn check(root: &Path, stage: impl FnOnce(&Path, &View, &Receiver<Event>)) {
    // The hidden child-process window owns the WebView2 STA and never takes focus.
    let host = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("Astra extension smoke check"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            600,
            400,
            None,
            None,
            None,
            None,
        )
        .expect("create a hidden WebView2 host")
    };
    let (view, events) = start_view(&root.join("profile"), host);
    stage(root, &view, &events);
    drop(view);
    unsafe {
        DestroyWindow(host).expect("destroy the hidden host window");
        CoUninitialize();
    }
}

fn start_view(profile: &Path, host: HWND) -> (View, Receiver<Event>) {
    let (tx, rx) = mpsc::channel();
    let events: SendEvent = Rc::new(move |event| {
        let _ = tx.send(event);
    });
    engine::initialize(profile, true, false, false, events.clone()).expect("initialize WebView2");
    let env = match wait(&rx) {
        Event::Ready(env) => env,
        Event::Error(_, error) => panic!("{error}"),
        _ => panic!("expected the WebView2 environment"),
    };
    let mut version = PWSTR::null();
    unsafe { env.raw.BrowserVersionString(&mut version) }.expect("read the WebView2 version");
    println!("WebView2 runtime: {}", webview2_com::take_pwstr(version));
    env.create(
        host.0 as isize,
        1,
        false,
        &model::Settings::default(),
        events,
    )
    .expect("create a WebView2 controller");
    let view = loop {
        match wait(&rx) {
            Event::Created(1, view) => break view,
            Event::Error(_, error) => panic!("{error}"),
            _ => {}
        }
    };
    (view, rx)
}

fn check_lifecycle(root: &Path, view: &View, events: &Receiver<Event>) {
    let folder = root.join("extension");
    let manifest = folder.join("manifest.json");
    let fixture = serde_json::json!({
        "name": "__MSG_appName__",
        "default_locale": "en",
        "version": "1.0",
        "manifest_version": 3,
        "permissions": ["storage"],
        "optional_host_permissions": ["http://localhost/*"],
        "content_scripts": [{
            "matches": ["http://127.0.0.1/*"],
            "js": ["fixture.js"],
            "run_at": "document_end"
        }]
    });
    let locale = folder.join("_locales/en");
    fs::create_dir_all(&locale).unwrap();
    fs::write(&manifest, fixture.to_string()).unwrap();
    fs::write(
        locale.join("messages.json"),
        serde_json::json!({ "appName": { "message": EXTENSION_NAME } }).to_string(),
    )
    .unwrap();
    fs::write(
        folder.join("fixture.js"),
        "document.documentElement.dataset.astraSmoke = 'loaded';",
    )
    .unwrap();

    let review = extensions::review(&folder).expect("review the unpacked manifest");
    for field in [
        EXTENSION_NAME,
        "storage",
        "http://localhost/*",
        "http://127.0.0.1/*",
    ] {
        assert!(review.contains(field), "permission review omitted {field}");
    }

    let install = || await_result(|cb| extensions::add_reviewed(&view.core, &folder, &review, cb));
    assert!(fixture_item(view).is_none());
    let mut edited = fixture.clone();
    edited["permissions"] = serde_json::json!(["tabs"]);
    fs::write(&manifest, edited.to_string()).unwrap();
    let error = install().expect_err("the permission edit must invalidate approval");
    assert!(
        error.contains("has changed"),
        "unexpected approval error: {error}"
    );
    assert!(fixture_item(view).is_none());
    fs::write(&manifest, fixture.to_string()).unwrap();

    let origin = start_page();
    install().expect("install the reviewed extension");
    let item = fixture_item(view).expect("WebView2 should list the installed fixture");
    assert!(item.enabled);
    assert_eq!(item.id.len(), 32);
    assert_eq!(read_marker(view, events, origin, 1), "\"loaded\"");

    await_result(|cb| item.enable(false, cb)).expect("disable the extension");
    let disabled = fixture_item(view).expect("a disabled extension should remain listed");
    assert!(!disabled.enabled);
    assert_eq!(read_marker(view, events, origin, 2), "\"\"");

    await_result(|cb| disabled.enable(true, cb)).expect("enable the extension");
    assert!(fixture_item(view).unwrap().enabled);
    assert_eq!(read_marker(view, events, origin, 3), "\"loaded\"");

    install().expect("reinstall from the same folder");
    let reinstalled = fixture_item(view).expect("the reinstalled extension should remain listed");
    assert_eq!(reinstalled.id, item.id);
    await_result(|cb| reinstalled.remove(cb)).expect("remove the extension");
    assert!(fixture_item(view).is_none());
    assert_eq!(read_marker(view, events, origin, 4), "\"\"");

    install().expect("install the extension for the restart check");
    let item = fixture_item(view).expect("WebView2 should list the fixture before restart");
    await_result(|cb| item.enable(false, cb)).expect("disable the extension before restart");
    assert!(!fixture_item(view).unwrap().enabled);
    println!("PASS manifest review, install, list, enable, disable, injection, reinstall, removal");
}

fn check_restart(_root: &Path, view: &View, _events: &Receiver<Event>) {
    let item = fixture_item(view).expect("WebView2 should list the fixture after restart");
    assert!(
        !item.enabled,
        "the extension should remain disabled after restart"
    );
    await_result(|cb| item.remove(cb)).expect("remove the fixture after restart");
    assert!(fixture_item(view).is_none());
    println!("PASS installed extension and disabled state persisted after process restart");
}

fn fixture_item(view: &View) -> Option<extensions::Item> {
    let items =
        await_result(|cb| extensions::list(&view.core, cb)).expect("list profile extensions");
    let mut fixture = items
        .into_iter()
        .filter(|item| !item.is_runtime_component() && item.name == EXTENSION_NAME);
    let item = fixture.next();
    assert!(fixture.next().is_none(), "duplicate smoke test extension");
    item
}

fn start_page() -> SocketAddr {
    let server = TcpListener::bind(("127.0.0.1", 0)).expect("bind the loopback fixture server");
    let origin = server.local_addr().unwrap();
    thread::spawn(move || {
        for connection in server.incoming() {
            let Ok(mut socket) = connection else { break };
            let mut request = [0; 4096];
            let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
            if !matches!(socket.read(&mut request), Ok(count) if count > 0) {
                continue;
            }
            let page =
                "<!doctype html><title>Astra extension smoke test</title><p>Local fixture</p>";
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            );
        }
    });
    origin
}

fn read_marker(view: &View, events: &Receiver<Event>, origin: SocketAddr, visit: u32) -> String {
    let page = HSTRING::from(format!("http://{origin}/?{visit}"));
    unsafe { view.core.Navigate(&page) }.expect("navigate to the loopback fixture");
    loop {
        if let Event::Complete(1, success) = wait(events) {
            assert!(success, "the loopback fixture failed to load");
            break;
        }
    }
    await_result(|callback| {
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |status, value| {
            callback(status.map(|()| value).map_err(|error| error.to_string()));
            Ok(())
        }));
        unsafe {
            view.core.ExecuteScript(
                w!("document.documentElement.dataset.astraSmoke || ''"),
                &handler,
            )
        }
        .expect("read the synthetic content script's marker");
    })
    .expect("read the marker result")
}

fn await_result<T: 'static>(call: impl FnOnce(Completion<T>)) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    call(Box::new(move |result| {
        let _ = tx.send(result);
    }));
    wait(&rx)
}

fn wait<T>(receiver: &Receiver<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match receiver.try_recv() {
            Ok(result) => return result,
            Err(TryRecvError::Disconnected) => panic!("the callback disconnected"),
            Err(TryRecvError::Empty) => {}
        }
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for a WebView2 callback"
        );
        thread::sleep(Duration::from_millis(5));
    }
}
