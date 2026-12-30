use super::*;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, GetThreadDesktop, SetThreadDesktop, DESKTOP_CREATEWINDOW,
    DESKTOP_READOBJECTS, DESKTOP_WRITEOBJECTS, HDESK,
};

struct TestDesktop {
    handle: HDESK,
    previous: HDESK,
}

impl TestDesktop {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("AstraDownloadWarning-{}-{stamp}", std::process::id());
        let name: Vec<_> = name.encode_utf16().chain([0]).collect();
        unsafe {
            let previous = GetThreadDesktop(GetCurrentThreadId());
            assert!(!previous.is_null());
            let handle = CreateDesktopW(
                name.as_ptr(),
                null(),
                null(),
                0,
                DESKTOP_CREATEWINDOW | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS,
                null(),
            );
            assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
            let desktop = Self { handle, previous };
            assert_ne!(
                SetThreadDesktop(handle),
                0,
                "{}",
                std::io::Error::last_os_error()
            );
            desktop
        }
    }
}

impl Drop for TestDesktop {
    fn drop(&mut self) {
        unsafe {
            SetThreadDesktop(self.previous);
            CloseDesktop(self.handle);
        }
    }
}

struct Owner(HWND);

impl Owner {
    fn new() -> Self {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Astra warning fixture"),
                WS_POPUP,
                20,
                20,
                700,
                500,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            assert!(!hwnd.is_null(), "{}", std::io::Error::last_os_error());
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Self(hwnd)
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0) };
    }
}

fn assert_warning(hwnd: HWND, owner: HWND, field: u16, expected: &str) {
    unsafe {
        assert_ne!(IsWindowVisible(hwnd), 0);
        assert_eq!(GetWindow(hwnd, GW_OWNER), owner);
        assert_eq!(
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE,
            WS_EX_NOACTIVATE
        );
        assert!(GetDlgItem(hwnd, i32::from(OPEN)).is_null());
        let label = GetDlgItem(hwnd, i32::from(field));
        let mut text = [0u16; 160];
        let len = GetWindowTextW(label, text.as_mut_ptr(), text.len() as i32);
        assert!(len > 0);
        assert_eq!(String::from_utf16_lossy(&text[..len as usize]), expected);
    }
}

fn current_warning(owner: HWND, expected: &str) -> HWND {
    let hwnd = DOWNLOAD_BANNER.get().expect("download warning window").hwnd;
    assert_warning(hwnd, owner, BODY, expected);
    hwnd
}

#[test]
#[ignore = "requires permission to create a disposable Win32 desktop"]
fn external_app_veto_replaces_only_the_owning_navigation_warning() {
    use NavigationBlock::{ExternalApp, UnsafeDestination};

    let _desktop = TestDesktop::new();
    let owner = Owner::new();
    let other = Owner::new();
    assert!(navigation_block(owner.0, UnsafeDestination));
    let first = NAVIGATION_BANNER.get().unwrap().hwnd;
    assert_warning(first, owner.0, TITLE, "Blocked unsafe navigation");

    assert!(!navigation_block(other.0, ExternalApp));
    assert_eq!(NAVIGATION_BANNER.get().unwrap().hwnd, first);
    assert!(navigation_block(owner.0, ExternalApp));
    let external = NAVIGATION_BANNER.get().unwrap().hwnd;
    assert_warning(external, owner.0, TITLE, "Blocked external app launch");
    assert_eq!(unsafe { IsWindow(first) }, 0);

    assert!(!navigation_block(owner.0, UnsafeDestination));
    assert!(!navigation_block(owner.0, ExternalApp));
    assert_eq!(NAVIGATION_BANNER.get().unwrap().hwnd, external);
    assert!(download_warning(owner.0, Warning::PolicyBlocked));
    assert_eq!(unsafe { IsWindow(external) }, 0);
    assert!(NAVIGATION_BANNER.get().is_none());
    assert!(!navigation_block(owner.0, ExternalApp));
}

#[test]
#[ignore = "requires permission to create a disposable Win32 desktop"]
fn download_warning_lifecycle_on_disposable_desktop() {
    let _desktop = TestDesktop::new();
    let owner = Owner::new();
    assert!(download_warning(owner.0, Warning::PolicyBlocked));
    let first = current_warning(owner.0, "A security policy blocked the download.");

    assert!(!download_warning(null_mut(), Warning::CancellationFailed));
    assert_eq!(DOWNLOAD_BANNER.get().unwrap().hwnd, first);
    assert!(download_warning(owner.0, Warning::CancellationFailed));
    let stronger = current_warning(
        owner.0,
        "Reputation settings unavailable. Cancellation failed. Do not open the file.",
    );
    assert_ne!(first, stronger);
    assert_eq!(unsafe { IsWindow(first) }, 0);
    assert!(!download_warning(owner.0, Warning::CancellationFailed));
    assert!(!download_warning(owner.0, Warning::ReputationRequired));
    assert_eq!(DOWNLOAD_BANNER.get().unwrap().hwnd, stronger);
    assert!(show(
        owner.0,
        "https://example.invalid",
        "Site notice",
        "",
        Box::new(|_| {})
    )
    .is_none());

    unsafe {
        SendMessageW(stronger, WM_COMMAND, usize::from(OPEN), 0);
        assert_ne!(IsWindow(stronger), 0);
        let dismiss = GetDlgItem(stronger, i32::from(DISMISS));
        assert!(!dismiss.is_null());
        SendMessageW(stronger, WM_COMMAND, usize::from(DISMISS), 0);
        assert_ne!(IsWindow(stronger), 0);
        SendMessageW(
            stronger,
            WM_COMMAND,
            usize::from(DISMISS),
            dismiss as LPARAM,
        );
        assert_eq!(IsWindow(stronger), 0);
    }
    assert!(DOWNLOAD_BANNER.get().is_none());

    assert!(download_warning(owner.0, Warning::ReputationRequired));
    let next = current_warning(
        owner.0,
        "Download canceled. WebView2 could not confirm the reputation check setting.",
    );
    unsafe { SendMessageW(next, WM_TIMER, EXPIRE, 0) };
    assert_eq!(unsafe { IsWindow(next) }, 0);
    assert!(DOWNLOAD_BANNER.get().is_none());

    let opened = Rc::new(Cell::new(false));
    let outcome = Rc::clone(&opened);
    // The disposable desktop has no foreground owner. Exercise the banner's
    // Open callback directly without asking Windows to activate the fixture.
    assert!(!site_banner_available(owner.0));
    let site = show_banner(
        owner.0,
        w!("Astra site notification"),
        "https://example.invalid",
        "Site notice",
        "",
        Some(Box::new(move |clicked| outcome.set(clicked))),
    )
    .expect("site notice after the download warning expired");
    unsafe {
        let open = GetDlgItem(site, i32::from(OPEN));
        assert!(!open.is_null());
        SendMessageW(site, WM_COMMAND, usize::from(OPEN), open as LPARAM);
        assert_eq!(IsWindow(site), 0);
    }
    assert!(opened.get());

    assert!(download_warning(owner.0, Warning::SecurityCheckFailed));
    let final_banner = current_warning(
        owner.0,
        "The file security check failed. Do not open the file.",
    );
    drop(owner);
    assert_eq!(unsafe { IsWindow(final_banner) }, 0);
    assert!(DOWNLOAD_BANNER.get().is_none());
}
