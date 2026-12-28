//! Run with `cargo run -p engine --example extension_pages` from the workspace root.
//! Probes two synthetic extension documents in a disposable WebView2 profile.

use engine::{extensions, security::NavigationBlock, Environment, Event, SendEvent, View};
use std::{
    env, fs,
    path::Path,
    process,
    rc::Rc,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use webview2_com::{
    take_pwstr, CreateCoreWebView2ControllerCompletedHandler, ExecuteScriptCompletedHandler,
    LaunchingExternalUriSchemeEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Controller, ICoreWebView2Environment10, ICoreWebView2_18,
        COREWEBVIEW2_WEB_ERROR_STATUS,
    },
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler,
};
use windows::{
    core::{w, Interface, BOOL, HSTRING, PWSTR},
    Win32::{
        Foundation::{E_POINTER, HWND},
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, TranslateMessage, MSG,
            PM_REMOVE, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        },
    },
};

const NAME: &str = "Astra synthetic extension page fixture";
const PAGES: [&str; 2] = ["options.html", "popup.html"];
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(15);
type Completion<T> = Box<dyn FnOnce(Result<T, String>)>;

const PROBE: &str = r#"
(async () => {
    const data = document.documentElement.dataset;
    try {
        const id = chrome.runtime.id;
        if (!id) throw new Error('Missing chrome.runtime.id');
        const key = `astra-fixture:${data.fixturePage}`;
        const value = `stored by ${id}/${data.fixturePage}`;
        await chrome.storage.local.set({ [key]: value });
        data.stored = (await chrome.storage.local.get(key))[key];
        data.runtimeId = id;
        data.result = 'ok';
    } catch (error) {
        data.result = String(error);
    }
})();
"#;

fn main() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("read system time")
        .as_nanos();
    let root = std::path::absolute(env::temp_dir())
        .expect("resolve the temporary directory")
        .join(format!("astra-extension-pages-{}-{nonce}", process::id()));
    fs::create_dir(&root).expect("create a fresh fixture and profile directory");
    println!("Disposable fixture and profile: {}", root.display());

    // SAFETY: The hidden host and all COM callbacks belong to this UI apartment.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .expect("initialize the WebView2 UI apartment");
    let host = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("Astra extension page probe"),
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
    }
    .expect("create a hidden WebView2 host");
    run(&root, host);
    unsafe {
        DestroyWindow(host).expect("destroy the hidden host");
        CoUninitialize();
    }
}

fn run(root: &Path, host: HWND) {
    let package = root.join("fixture");
    write_fixture(&package);

    let (tx, rx) = mpsc::channel();
    let events: SendEvent = Rc::new(move |event| {
        let _ = tx.send(event);
    });
    engine::initialize(&root.join("profile"), true, false, false, events.clone())
        .expect("initialize the disposable WebView2 profile");
    let env = match wait(&rx) {
        Event::Ready(env) => env,
        Event::Error(_, error) => panic!("{error}"),
        _ => panic!("expected the WebView2 environment"),
    };
    env.create(
        host.0 as isize,
        1,
        false,
        &model::Settings::default(),
        events,
    )
    .expect("create the regular Astra controller");
    let view = loop {
        match wait(&rx) {
            Event::Created(1, view) => break view,
            Event::Error(_, error) => panic!("{error}"),
            _ => {}
        }
    };
    println!(
        "WebView2 runtime: {}",
        extensions::runtime_version(&view.core).expect("read the runtime version")
    );

    let review = extensions::review(&package).expect("review the unpacked package");
    for field in [NAME, "storage", PAGES[0], PAGES[1]] {
        assert!(review.contains(field), "extension review omitted {field}");
    }
    await_result(|callback| extensions::add_reviewed(&view.core, &package, &review, callback))
        .expect("install the reviewed fixture");
    let fixture = installed(&view);
    assert!(fixture.enabled, "the fixture should start enabled");
    assert_eq!(fixture.id.len(), 32);
    assert!(fixture.id.bytes().all(|byte| (b'a'..=b'p').contains(&byte)));

    for page in PAGES {
        let url = format!("chrome-extension://{}/{page}", fixture.id);
        check_regular_tab(&view, &rx, &url);
        match probe_page(&env, host, &fixture.id, page, &url) {
            Ok(()) => println!("Enabled {page}: verified runtime.id and storage.local"),
            Err(reason) => println!("Enabled {page}: unavailable ({reason})"),
        }
    }

    await_result(|callback| fixture.enable(false, callback)).expect("disable the fixture");
    let disabled = installed(&view);
    assert_eq!(disabled.id, fixture.id);
    assert!(!disabled.enabled);
    for page in PAGES {
        let url = format!("chrome-extension://{}/{page}", fixture.id);
        let reason = probe_page(&env, host, &fixture.id, page, &url)
            .expect_err("a disabled extension page must not prove access to extension APIs");
        println!("Disabled {page}: unavailable ({reason})");
    }
    await_result(|callback| disabled.remove(callback)).expect("remove the fixture");
}

fn write_fixture(package: &Path) {
    fs::create_dir(package).expect("create the synthetic extension package");
    let manifest = serde_json::json!({
        "name": NAME,
        "version": "1.0",
        "manifest_version": 3,
        "permissions": ["storage"],
        "options_ui": {"page": PAGES[0], "open_in_tab": true},
        "action": {"default_popup": PAGES[1]},
        "content_security_policy": {
            "extension_pages": "default-src 'none'; script-src 'self'; object-src 'none'"
        }
    });
    fs::write(package.join("manifest.json"), manifest.to_string()).expect("write the manifest");
    for page in PAGES {
        let html = format!(
            "<!doctype html><html data-fixture-page=\"{page}\"><title>{page}</title>\
             <script defer src=\"probe.js\"></script><h1>{page}</h1></html>"
        );
        fs::write(package.join(page), html).expect("write the extension page");
    }
    fs::write(package.join("probe.js"), PROBE).expect("write the extension page script");
}

fn installed(view: &View) -> extensions::Item {
    let items = await_result(|callback| extensions::list(&view.core, callback))
        .expect("list the installed profile extensions");
    let mut matches = items.into_iter().filter(|item| item.name == NAME);
    let item = matches
        .next()
        .expect("find the installed synthetic fixture");
    assert!(matches.next().is_none(), "duplicate synthetic fixture");
    item
}

fn check_regular_tab(view: &View, events: &Receiver<Event>, url: &str) {
    assert!(!model::navigation::allowed(url));
    if let Err(error) = unsafe { view.core.Navigate(&HSTRING::from(url)) } {
        println!("Regular Astra tab: Navigate rejected {url} ({error})");
        return;
    }
    loop {
        match wait(events) {
            Event::NavigationBlocked(1, NavigationBlock::UnsafeDestination) => {
                println!("Regular Astra tab: blocked {url}");
                return;
            }
            Event::Complete(1, _) => panic!("regular tab navigation escaped the URL policy: {url}"),
            Event::Error(_, error) => panic!("{error}"),
            _ => {}
        }
    }
}

fn isolated_controller(env: &Environment, host: HWND) -> ICoreWebView2Controller {
    await_result(|callback| {
        let completed = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
            move |status, controller| {
                callback(
                    status
                        .map_err(|error| error.to_string())
                        .and_then(|()| controller.ok_or_else(|| "Missing controller".to_owned())),
                );
                Ok(())
            },
        ));
        // SAFETY: Uses the same environment and non-private profile as the installer.
        unsafe {
            let env = env.raw.cast::<ICoreWebView2Environment10>().unwrap();
            let options = env.CreateCoreWebView2ControllerOptions().unwrap();
            options.SetProfileName(w!("Default")).unwrap();
            options.SetIsInPrivateModeEnabled(false).unwrap();
            env.CreateCoreWebView2ControllerWithOptions(host, &options, &completed)
                .expect("submit creation of the isolated controller");
        }
    })
    .expect("create the isolated controller")
}

fn probe_page(
    env: &Environment,
    host: HWND,
    id: &str,
    page: &str,
    url: &str,
) -> Result<(), String> {
    let controller = isolated_controller(env, host);
    let result = read_extension_page(&controller, id, page, url);
    unsafe { controller.Close() }.expect("close the isolated controller");
    result
}

fn read_extension_page(
    controller: &ICoreWebView2Controller,
    id: &str,
    page: &str,
    url: &str,
) -> Result<(), String> {
    let expected = url.to_owned();
    let (tx, rx) = mpsc::channel();
    // SAFETY: Configure the isolated controller before its only Navigate call.
    let core = unsafe {
        controller.SetIsVisible(false).unwrap();
        let core = controller
            .CoreWebView2()
            .unwrap()
            .cast::<ICoreWebView2_18>()
            .unwrap();
        let settings = core.Settings().unwrap();
        settings.SetAreHostObjectsAllowed(false).unwrap();
        settings.SetIsWebMessageEnabled(false).unwrap();
        let mut host_objects = BOOL::from(true);
        let mut messages = BOOL::from(true);
        settings.AreHostObjectsAllowed(&mut host_objects).unwrap();
        settings.IsWebMessageEnabled(&mut messages).unwrap();
        assert!(!host_objects.as_bool() && !messages.as_bool());

        let mut token = 0;
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let args = args.ok_or(E_POINTER)?;
                let mut uri = PWSTR::null();
                let read = args.Uri(&mut uri);
                let url = take_pwstr(uri);
                if read.is_err() || url != expected {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )
        .unwrap();
        core.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
                args.ok_or(E_POINTER)?.SetCancel(true)
            })),
            &mut token,
        )
        .unwrap();
        core.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                args.ok_or(E_POINTER)?.SetHandled(true)
            })),
            &mut token,
        )
        .unwrap();
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                let args = args.ok_or(E_POINTER)?;
                let result = (|| {
                    let mut success = BOOL::default();
                    args.IsSuccess(&mut success)?;
                    let mut error = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                    if !success.as_bool() {
                        args.WebErrorStatus(&mut error)?;
                    }
                    Ok::<_, windows::core::Error>((success.as_bool(), error.0))
                })();
                let _ = tx.send(result);
                Ok(())
            })),
            &mut token,
        )
        .unwrap();
        core
    };

    unsafe { core.Navigate(&HSTRING::from(url)) }
        .map_err(|error| format!("Navigate rejected the URL: {error}"))?;
    let (success, error) = wait(&rx).expect("read the WebView2 navigation result");
    if !success {
        return Err(format!(
            "navigation failed with WebView2 error status {error}"
        ));
    }

    let script = w!(
        "[location.href, document.documentElement.dataset.fixturePage || '', \
                     document.documentElement.dataset.runtimeId || '', \
                     document.documentElement.dataset.stored || '', \
                     document.documentElement.dataset.result || '']"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let expected_value = format!("stored by {id}/{page}");
    loop {
        let json = await_result(|callback| {
            let completed = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
                callback(status.map(|()| json).map_err(|error| error.to_string()));
                Ok(())
            }));
            unsafe { core.ExecuteScript(script, &completed) }.expect("read the fixture DOM marker");
        })
        .expect("read the fixture script result");
        let [location, fixture_page, runtime_id, stored, result]: [String; 5] =
            serde_json::from_str(&json).expect("decode the fixture DOM marker");
        if location != url || fixture_page != page {
            return Err(format!(
                "the fixture document did not load (observed {location})"
            ));
        }
        if result == "ok" && runtime_id == id && stored == expected_value {
            return Ok(());
        }
        if !result.is_empty() || Instant::now() >= deadline {
            return Err(format!(
                "extension API check did not pass (marker: {result:?})"
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn await_result<T: 'static>(call: impl FnOnce(Completion<T>)) -> Result<T, String> {
    let (tx, rx) = mpsc::channel();
    call(Box::new(move |result| {
        let _ = tx.send(result);
    }));
    wait(&rx)
}

fn wait<T>(receiver: &Receiver<T>) -> T {
    let deadline = Instant::now() + CALLBACK_TIMEOUT;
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
