//! cargo test -p engine live_thumbnail -- --ignored --nocapture
//! cargo test -p engine live_slickdeals_lite -- --ignored --nocapture
use crate::{initialize, Event};
use std::{
    fs,
    path::Path,
    rc::Rc,
    sync::mpsc::{channel, Receiver},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, ExecuteScriptCompletedHandler,
    Microsoft::Web::WebView2::Win32::ICoreWebView2Controller, NavigationCompletedEventHandler,
};
use windows::{
    core::{w, BOOL},
    Win32::{
        Foundation::{HWND, RECT},
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, TranslateMessage, MSG,
            PM_REMOVE, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        },
    },
};

fn wait<T>(rx: Receiver<T>) -> T {
    wait_for(rx, Duration::from_secs(4))
}

fn wait_for<T>(rx: Receiver<T>, timeout: Duration) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(result) = rx.try_recv() {
            return result;
        }
        assert!(Instant::now() < deadline, "WebView2 callback timed out");
        let mut msg = MSG::default();
        unsafe {
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                continue;
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn create_view(host: HWND, profile: &Path) -> ICoreWebView2Controller {
    let (tx, rx) = channel();
    initialize(
        profile,
        false,
        false,
        false,
        Rc::new(move |event| {
            let _ = tx.send(event);
        }),
    )
    .unwrap();
    let env = match wait_for(rx, Duration::from_secs(10)) {
        Event::Ready(env) => env,
        Event::Error(_, message) => panic!("{message}"),
        _ => panic!("expected a WebView2 environment"),
    };
    let (tx, rx) = channel();
    let created =
        CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, view| {
            let _ = tx.send(result.map(|()| view));
            Ok(())
        }));
    unsafe { env.raw.CreateCoreWebView2Controller(host, &created) }.unwrap();
    wait_for(rx, Duration::from_secs(12)).unwrap().unwrap()
}

fn capture(host: HWND, profile: &Path) -> Option<Vec<u8>> {
    let view = create_view(host, profile);
    let core = unsafe { view.CoreWebView2() }.unwrap();
    let (tx, rx) = channel();
    let loaded = NavigationCompletedEventHandler::create(Box::new(move |_, args| {
        let mut success = BOOL::default();
        if let Some(args) = args {
            unsafe { args.IsSuccess(&mut success)? };
        }
        let _ = tx.send(success.as_bool());
        Ok(())
    }));
    let mut token = 0;
    unsafe {
        view.SetBounds(RECT {
            left: 0,
            top: 0,
            right: 1600,
            bottom: 900,
        })
        .unwrap();
        view.SetIsVisible(true).unwrap();
        view.SetZoomFactor(1.25).unwrap();
        core.add_NavigationCompleted(&loaded, &mut token).unwrap();
        core.NavigateToString(w!("<!doctype html><style>body{margin:0;height:500vh;background:linear-gradient(90deg,red,blue)}</style>")).unwrap();
    }
    assert!(wait(rx));
    unsafe { core.remove_NavigationCompleted(token) }.unwrap();
    // Switch back before pumping the asynchronous layout response. A fresh
    // request below must still succeed and never revive the cancelled one.
    let cancelled = Rc::new(core.clone());
    let (tx, cancelled_rx) = channel();
    super::thumbnail(Rc::downgrade(&cancelled), move |bytes| {
        let _ = tx.send(bytes);
    });
    drop(cancelled);
    let active = Rc::new(core.clone());
    let (tx, rx) = channel();
    super::thumbnail(Rc::downgrade(&active), move |bytes| {
        let _ = tx.send(bytes);
    });
    unsafe {
        view.SetBounds(RECT {
            left: -1601,
            top: -901,
            right: -1,
            bottom: -1,
        })
    }
    .unwrap();
    assert!(wait(cancelled_rx).is_none());
    let result = wait(rx);
    drop(active);
    unsafe { view.SetIsVisible(false) }.unwrap();
    unsafe { view.Close() }.unwrap();
    result
}

fn with_hidden_host<T>(test: impl FnOnce(HWND, &Path) -> T + std::panic::UnwindSafe) -> T {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let profile =
        std::env::temp_dir().join(format!("astra-webview-test-{}-{nonce}", std::process::id()));
    fs::create_dir(&profile).unwrap();
    let host = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("Astra WebView2 test"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            1600,
            900,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    };
    let result = std::panic::catch_unwind(|| test(host, &profile));
    unsafe {
        DestroyWindow(host).unwrap();
        CoUninitialize();
    }
    for _ in 0..30 {
        if fs::remove_dir_all(&profile).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !profile.exists(),
        "could not clean up {}",
        profile.display()
    );
    result.unwrap_or_else(|error| std::panic::resume_unwind(error))
}

#[test]
#[ignore = "requires WebView2 and a desktop session"]
fn live_thumbnail() {
    let png = with_hidden_host(capture).expect("missing thumbnail while switching away");
    let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
    println!(
        "1600x900 viewport at 125% zoom: {width}x{height} PNG, {} bytes",
        png.len()
    );
    assert_eq!(width, 320);
    // The tall fixture can have a vertical scrollbar, depending on the OS.
    assert!((179..=192).contains(&height));
}

#[test]
#[ignore = "requires WebView2, a desktop session, and public Slickdeals access"]
fn live_slickdeals_lite() {
    with_hidden_host(|host, profile| {
        let (tx, rx) = channel();
        initialize(
            profile,
            true,
            true,
            true,
            Rc::new(move |event| {
                let _ = tx.send(event);
            }),
        )
        .unwrap();
        let env = match wait_for(rx, Duration::from_secs(10)) {
            Event::Ready(env) => env,
            Event::Error(_, msg) => panic!("{msg}"),
            _ => panic!("expected environment"),
        };
        let settings = model::Settings {
            block_ads: true,
            lightweight_x: true,
            compact_javascript: true,
            lean_streaming: true,
            extensions: true,
            ..Default::default()
        };
        let (tx, rx) = channel();
        env.create(
            host.0 as isize,
            1,
            false,
            &settings,
            Rc::new(move |event| {
                if matches!(event, Event::Created(..) | Event::Error(..)) {
                    let _ = tx.send(event);
                }
            }),
        )
        .unwrap();
        let tab = match wait_for(rx, Duration::from_secs(12)) {
            Event::Created(_, view) => view,
            Event::Error(_, msg) => panic!("{msg}"),
            _ => panic!("expected view"),
        };
        let view = &tab.controller;
        let core = &tab.core;
        unsafe {
            view.SetBounds(RECT {
                left: 0,
                top: 0,
                right: 1400,
                bottom: 850,
            })
            .unwrap();
            view.SetIsVisible(true).unwrap();
        }
        tab.navigate_address("https://slickdeals.net/").unwrap();
        let deadline = Instant::now() + Duration::from_secs(14);
        let (before, after) = loop {
            thread::sleep(Duration::from_millis(100));
            let (tx, rx) = channel();
            let inspected = ExecuteScriptCompletedHandler::create(Box::new(move |status, json| {
                let _ = tx.send(status.map(|()| json));
                Ok(())
            }));
            unsafe {
                core.ExecuteScript(
                w!(r#"(() => {
                    const lite = document.getElementById('astra-lite');
                    if (!lite) return [false, 0, 0];
                    const visibleDeals = () => Array.from(lite.querySelectorAll('li:not([hidden])'))
                        .filter(card => /^https?:/.test(card.querySelector('a[href]')?.href ?? '')).length;
                    const before = visibleDeals();
                    document.getElementById('astra-more')?.click();
                    return [true, before, visibleDeals()];
                })()"#),
                &inspected,
            )
            .unwrap();
            }
            let json = wait_for(rx, Duration::from_secs(10)).unwrap();
            if let Ok((true, before, after)) = serde_json::from_str::<(bool, usize, usize)>(&json) {
                break (before, after);
            }
            assert!(Instant::now() < deadline, "no Lite document");
        };
        if std::env::var_os("ASTRA_MEASURE_LITE").is_some() {
            let mut pid = 0;
            unsafe { core.BrowserProcessId(&mut pid) }.unwrap();
            println!("Browser PID {pid}");
            thread::sleep(Duration::from_secs(3));
        }
        drop(tab);
        assert!(before > 0, "Slickdeals Lite has no visible deal links");
        assert!(after > before, "Show more left {before} deal links visible");
        println!("Slickdeals Lite showed {before} deal links, then {after} after Show more");
    });
}
