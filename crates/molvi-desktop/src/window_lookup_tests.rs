//! Real Win32 regression: two processes may have identical overlay titles.
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain(Some(0)).collect()
}

struct TestWindow(HWND);
impl TestWindow {
    fn new(title: &str) -> Self {
        let class = wide("STATIC");
        let title = wide(title);
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                20,
                20,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "Could not create Win32 fixture window");
        Self(hwnd)
    }
}
impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

struct FixtureProcess(Child, std::path::PathBuf);
impl Drop for FixtureProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_file(&self.1);
    }
}

// This same test executable doubles as a tiny foreign window process. Without
// the fixture environment this is a no-op, not an ignored integration test.
#[test]
fn foreign_window_fixture() {
    let Ok(title) = std::env::var("MOLVI_WINDOW_FIXTURE_TITLE") else {
        return;
    };
    let ready = std::env::var_os("MOLVI_WINDOW_FIXTURE_READY").unwrap();
    let _window = TestWindow::new(&title);
    std::fs::write(ready, b"ready").unwrap();
    std::thread::sleep(Duration::from_secs(15));
}

#[test]
fn lookup_ignores_foreign_windows_with_the_same_title() {
    let title = format!("Molviflow window owner regression {}", std::process::id());
    let ready =
        std::env::temp_dir().join(format!("molvi-window-owner-{}.ready", std::process::id()));
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "window_lookup_tests::foreign_window_fixture",
            "--nocapture",
        ])
        .env("MOLVI_WINDOW_FIXTURE_TITLE", &title)
        .env("MOLVI_WINDOW_FIXTURE_READY", &ready)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut fixture = FixtureProcess(child, ready);
    let started = Instant::now();
    while !fixture.1.exists() {
        assert!(
            fixture.0.try_wait().unwrap().is_none(),
            "Foreign fixture exited early"
        );
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "Foreign fixture timed out"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // The old global FindWindowW returned the foreign HWND here, letting this
    // controller reposition another copy on every 16ms tracking tick.
    let foreign = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(
            std::ptr::null(),
            wide(&title).as_ptr(),
        )
    };
    assert!(
        !foreign.is_null(),
        "Foreign fixture must be visible to the old lookup"
    );
    assert!(crate::find_hwnd_by_title(&title).is_null());
    let own = TestWindow::new(&title);
    assert_eq!(crate::find_hwnd_by_title(&title), own.0);
    drop(own);
    assert!(crate::find_hwnd_by_title(&title).is_null());
}
