//! cargo test -p engine live_thumbnail -- --ignored --nocapture
use crate::{initialize, Event};
use std::{
    fs,
    rc::Rc,
    sync::mpsc::{channel, Receiver},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use webview2_com::{CreateCoreWebView2ControllerCompletedHandler, NavigationCompletedEventHandler};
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
    let deadline = Instant::now() + Duration::from_secs(4);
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

fn capture(host: HWND, profile: &std::path::Path) -> Option<Vec<u8>> {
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
    let env = match wait(rx) {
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
    let view = wait(rx).unwrap().unwrap();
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

#[test]
#[ignore = "requires WebView2 and a desktop session"]
fn live_thumbnail() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let profile =
        std::env::temp_dir().join(format!("astra-preview-{}-{nonce}", std::process::id()));
    fs::create_dir(&profile).unwrap();
    let host = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("Astra preview test"),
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
    let png = std::panic::catch_unwind(|| capture(host, &profile));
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
    let png = png
        .unwrap()
        .expect("missing thumbnail while switching away");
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
